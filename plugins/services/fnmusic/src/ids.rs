use std::collections::{BTreeMap, HashMap};

use lxsc_proto::{
    AlbumRef, ArtistRef, Track,
    host::{StorageGetRequest, StoragePutItem, StoragePutRequest},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::common::{Call, FnError, FnResult};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum Resource {
    Track { id: String },
    Playlist { id: String },
    Album { album: AlbumRef },
    Artist { artist: ArtistRef },
    Cover { id: String },
    Board { id: String },
}

pub fn identifier(kind: &str, id: &str) -> String {
    let hash = Sha256::digest(format!("lxsc:fnmusic:{kind}:{id}"));
    hex::encode(&hash[..16])
}

pub fn valid_guid(guid: &str) -> bool {
    guid.len() == 32
        && guid
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

impl Resource {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Track { .. } => "track",
            Self::Playlist { .. } => "playlist",
            Self::Album { .. } => "album",
            Self::Artist { .. } => "artist",
            Self::Cover { .. } => "cover",
            Self::Board { .. } => "board",
        }
    }
    pub fn guid(&self) -> String {
        let id = match self {
            Self::Track { id }
            | Self::Playlist { id }
            | Self::Cover { id }
            | Self::Board { id } => id.clone(),
            // 引用身份不含封面或数量等可变元数据，也不把不同平台的同名实体合并。
            Self::Artist { artist } => serde_json::to_string(&(
                &artist.platform,
                artist
                    .id
                    .as_deref()
                    .filter(|id| !id.is_empty() && *id != "0")
                    .map(|id| ("id", id))
                    .unwrap_or(("name", artist.name.trim())),
            ))
            .unwrap(),
            Self::Album { album } => {
                let key = album
                    .id
                    .as_deref()
                    .filter(|id| !id.is_empty() && *id != "0");
                serde_json::to_string(&(
                    &album.platform,
                    key.map(|id| ("id", id))
                        .unwrap_or(("name", album.name.trim())),
                    if key.is_some() {
                        ""
                    } else {
                        album.artist.trim()
                    },
                ))
                .unwrap()
            }
        };
        identifier(self.kind(), &id)
    }
    fn merge(self, old: &Self) -> Self {
        match (self, old) {
            (Self::Artist { mut artist }, Self::Artist { artist: before }) => {
                artist.avatar = artist.avatar.or_else(|| before.avatar.clone());
                artist.album_count = artist.album_count.or(before.album_count);
                Self::Artist { artist }
            }
            (Self::Album { mut album }, Self::Album { album: before }) => {
                album.cover = album.cover.or_else(|| before.cover.clone());
                album.artist_id = album.artist_id.or_else(|| before.artist_id.clone());
                album.publish_time = album.publish_time.or(before.publish_time);
                album.track_count = album.track_count.or(before.track_count);
                Self::Album { album }
            }
            (resource, _) => resource,
        }
    }
}

pub fn artist_from_track(track: &Track) -> ArtistRef {
    let artist = track.artists.first();
    ArtistRef {
        platform: track.platform.clone(),
        id: artist.and_then(|artist| artist.id.clone()),
        name: artist.map(|artist| artist.name.clone()).unwrap_or_default(),
        avatar: None,
        album_count: None,
    }
}

pub fn album_from_track(track: &Track) -> AlbumRef {
    AlbumRef {
        platform: track.platform.clone(),
        id: track.album.as_ref().and_then(|album| album.id.clone()),
        name: track
            .album
            .as_ref()
            .map(|album| album.name.clone())
            .unwrap_or_default(),
        artist: track
            .artists
            .first()
            .map(|artist| artist.name.clone())
            .unwrap_or_default(),
        artist_id: track.artists.first().and_then(|artist| artist.id.clone()),
        cover: track.cover.clone(),
        publish_time: None,
        track_count: None,
    }
}

pub fn track_resources(track: &Track) -> Vec<Resource> {
    let mut resources = vec![
        Resource::Track {
            id: track.id.clone().unwrap_or_else(|| track.host_id()),
        },
        Resource::Album {
            album: album_from_track(track),
        },
    ];
    for artist in &track.artists {
        resources.push(Resource::Artist {
            artist: ArtistRef {
                platform: track.platform.clone(),
                id: artist.id.clone(),
                name: artist.name.clone(),
                avatar: None,
                album_count: None,
            },
        });
    }
    resources
}

fn storage_key(guid: &str) -> String {
    format!("guid/v1/{guid}")
}

impl Call {
    /// 先批量读出缺失的热点，再批量落持久映射，成功以后才允许向客户端输出 GUID。
    pub async fn register(&self, resources: Vec<Resource>) -> FnResult<()> {
        let mut wanted = BTreeMap::new();
        for resource in resources {
            wanted.insert(resource.guid(), resource);
        }
        let mut before = HashMap::new();
        let missing: Vec<String> = {
            let mut cache = self.app.mappings.lock().unwrap();
            wanted
                .keys()
                .filter_map(|guid| {
                    if let Some(resource) = cache.get(guid) {
                        before.insert(guid.clone(), resource);
                        None
                    } else {
                        Some(guid.clone())
                    }
                })
                .collect()
        };
        // 每批不超过 256 项，避免请求体/宿主实现的批量上限，也适用于 2000 首歌单。
        for guids in missing.chunks(256) {
            let response = self
                .host
                .storage_get(&StorageGetRequest {
                    keys: guids.iter().map(|guid| storage_key(guid)).collect(),
                })
                .await?;
            for guid in guids {
                if let Some(value) = response.items.get(&storage_key(guid)) {
                    let resource: Resource = serde_json::from_value(value.clone())
                        .map_err(|_| FnError::upstream("持久资源映射无效"))?;
                    if resource.guid() != *guid {
                        return Err(FnError::upstream("持久资源映射不一致"));
                    }
                    before.insert(guid.clone(), resource);
                }
            }
        }
        let mut changed = Vec::new();
        for (guid, resource) in &mut wanted {
            if let Some(old) = before.get(guid) {
                *resource = resource.clone().merge(old);
            }
            if before.get(guid) != Some(resource) {
                let value = serde_json::to_value(&*resource)
                    .map_err(|_| FnError::upstream("资源映射无法编码"))?;
                let item = StoragePutItem {
                    key: storage_key(guid),
                    value,
                    ttl_ms: None,
                };
                item.validate()
                    .map_err(|_| FnError::upstream("资源引用超过存储上限"))?;
                changed.push(item);
            }
        }
        for items in changed.chunks(128) {
            self.host
                .storage_put(&StoragePutRequest {
                    items: items.to_vec(),
                })
                .await?;
        }
        let mut cache = self.app.mappings.lock().unwrap();
        for (guid, resource) in wanted {
            cache.insert(guid, resource);
        }
        Ok(())
    }
    pub async fn resolve_many(&self, guids: &[String], kind: &str) -> FnResult<Vec<Resource>> {
        if guids.iter().any(|guid| !valid_guid(guid)) {
            return Err(FnError::not_found());
        }
        let mut found = HashMap::new();
        let missing: Vec<String> = {
            let mut cache = self.app.mappings.lock().unwrap();
            guids
                .iter()
                .filter_map(|guid| {
                    if let Some(resource) = cache.get(guid) {
                        found.insert(guid.clone(), resource);
                        None
                    } else {
                        Some(guid.clone())
                    }
                })
                .collect()
        };
        for guids in missing.chunks(256) {
            let response = self
                .host
                .storage_get(&StorageGetRequest {
                    keys: guids.iter().map(|guid| storage_key(guid)).collect(),
                })
                .await?;
            let mut cache = self.app.mappings.lock().unwrap();
            for guid in guids {
                let value = response
                    .items
                    .get(&storage_key(guid))
                    .ok_or_else(FnError::not_found)?;
                let resource: Resource = serde_json::from_value(value.clone())
                    .map_err(|_| FnError::upstream("持久资源映射无效"))?;
                if resource.guid() != *guid {
                    return Err(FnError::upstream("持久资源映射不一致"));
                }
                cache.insert(guid.clone(), resource.clone());
                found.insert(guid.clone(), resource);
            }
        }
        guids
            .iter()
            .map(|guid| {
                let resource = found.get(guid).cloned().ok_or_else(FnError::not_found)?;
                if resource.kind() != kind {
                    return Err(FnError::not_found());
                }
                Ok(resource)
            })
            .collect()
    }
    pub async fn resolve(&self, guid: &str, kind: &str) -> FnResult<Resource> {
        self.resolve_many(&[guid.into()], kind)
            .await?
            .into_iter()
            .next()
            .ok_or_else(FnError::not_found)
    }
    pub async fn server_id(&self) -> FnResult<&str> {
        self.app
            .server_id
            .get_or_try_init(|| async {
                let info = self.host.info().await?;
                info.validate()
                    .map_err(|_| FnError::upstream("宿主服务器标识无效"))?;
                Ok::<_, FnError>(info.server_id)
            })
            .await
            .map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 歌手_guid_隔离平台并忽略可变元数据且零_id_按名称退化() {
        let mut artist = ArtistRef {
            platform: "fa".into(),
            id: Some("artist-1".into()),
            name: "同名歌手".into(),
            avatar: None,
            album_count: None,
        };
        let before = Resource::Artist {
            artist: artist.clone(),
        }
        .guid();
        artist.name = "更新名称".into();
        artist.avatar = Some("https://images.invalid/updated".into());
        artist.album_count = Some(42);
        assert_eq!(
            before,
            Resource::Artist {
                artist: artist.clone()
            }
            .guid()
        );
        artist.platform = "fb".into();
        assert_ne!(
            before,
            Resource::Artist {
                artist: artist.clone()
            }
            .guid()
        );
        artist.id = Some("0".into());
        let by_name = Resource::Artist {
            artist: artist.clone(),
        }
        .guid();
        artist.id = None;
        assert_eq!(by_name, Resource::Artist { artist }.guid());
        assert!(valid_guid(&before));
        assert!(!valid_guid(&before.to_uppercase()));
    }

    #[test]
    fn 无_id_专辑按平台名称与歌手区分且不受封面日期数量变化影响() {
        let mut album = AlbumRef {
            platform: "fa".into(),
            id: None,
            name: "同名专辑".into(),
            artist: "歌手一".into(),
            artist_id: None,
            cover: None,
            publish_time: None,
            track_count: None,
        };
        let before = Resource::Album {
            album: album.clone(),
        }
        .guid();
        album.cover = Some("https://images.invalid/album".into());
        album.publish_time = Some(1700000000000);
        album.track_count = Some(12);
        album.artist_id = Some("artist-1".into());
        assert_eq!(
            before,
            Resource::Album {
                album: album.clone()
            }
            .guid()
        );
        album.artist = "歌手二".into();
        assert_ne!(
            before,
            Resource::Album {
                album: album.clone()
            }
            .guid()
        );
        album.id = Some("album-1".into());
        let identified = Resource::Album {
            album: album.clone(),
        }
        .guid();
        album.artist = "更新歌手".into();
        album.name = "更新专辑名".into();
        assert_eq!(identified, Resource::Album { album }.guid());
    }
}
