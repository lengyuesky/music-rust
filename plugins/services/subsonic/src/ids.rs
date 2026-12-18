use std::collections::{BTreeMap, HashSet};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use lxsc_plugin_sdk::HostClient;
use lxsc_proto::{AlbumRef, ArtistRef, host::*};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::response::{ApiError, ApiResult};

const PREFIX: &str = "refs/v1/";

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub(crate) enum Reference {
    Artist { artist: ArtistRef },
    Album { album: AlbumRef },
}

impl Reference {
    fn id(&self) -> String {
        match self {
            Self::Artist { artist } => artist_id(artist),
            Self::Album { album } => album_id(album),
        }
    }
}

/// 只保留本次请求的待写引用；持久化成功之后才允许把 ID 返回客户端。
#[derive(Default)]
pub(crate) struct IdMap {
    pending: BTreeMap<String, Reference>,
    searched: HashSet<String>,
}

impl IdMap {
    pub fn artist(&mut self, artist: &ArtistRef) -> String {
        let id = artist_id(artist);
        let mut artist = artist.clone();
        if let Some(Reference::Artist { artist: previous }) = self.pending.get(&id) {
            artist.avatar = artist.avatar.or_else(|| previous.avatar.clone());
            artist.album_count = artist.album_count.or(previous.album_count);
        }
        self.pending
            .insert(id.clone(), Reference::Artist { artist });
        id
    }

    pub fn album(&mut self, album: &AlbumRef) -> String {
        let id = album_id(album);
        let mut album = album.clone();
        if let Some(Reference::Album { album: previous }) = self.pending.get(&id) {
            // 同请求内的曲目摘要也不能抹掉刚读到的完整专辑资料。
            fill_album(&mut album, previous);
        }
        self.pending.insert(id.clone(), Reference::Album { album });
        id
    }

    pub fn mark_searched(&mut self, id: &str) {
        self.searched.insert(id.to_owned());
    }

    pub async fn resolve(&self, host: &HostClient, id: &str) -> ApiResult<Reference> {
        if !valid_id(id) {
            return Err(ApiError::not_found());
        }
        if let Some(reference) = self.pending.get(id) {
            return Ok(reference.clone());
        }
        let key = format!("{PREFIX}{id}");
        let response = host
            .storage_get(&StorageGetRequest {
                keys: vec![key.clone()],
            })
            .await?;
        let reference: Reference = serde_json::from_value(
            response
                .items
                .get(&key)
                .cloned()
                .ok_or_else(ApiError::not_found)?,
        )
        .map_err(|_| ApiError::not_found())?;
        // 即使私有存储里存在损坏值，也不允许把一个 ID 解释成另一个实体。
        if reference.id() != id {
            return Err(ApiError::not_found());
        }
        Ok(reference)
    }

    pub async fn resolve_artist(&self, host: &HostClient, id: &str) -> ApiResult<ArtistRef> {
        match self.resolve(host, id).await? {
            Reference::Artist { artist } => Ok(artist),
            _ => Err(ApiError::not_found()),
        }
    }

    pub async fn resolve_album(&self, host: &HostClient, id: &str) -> ApiResult<AlbumRef> {
        match self.resolve(host, id).await? {
            Reference::Album { album } => Ok(album),
            _ => Err(ApiError::not_found()),
        }
    }

    /// 资料库曲目只有专辑摘要；批量恢复已知附属资料，不为列表扫描在线专辑。
    pub async fn restore_albums(
        &self,
        host: &HostClient,
        mut albums: Vec<&mut AlbumRef>,
    ) -> ApiResult<()> {
        // 同样限制响应体大小；单个引用最多 64 KiB。
        for batch in albums.chunks_mut(64) {
            let existing = host
                .storage_get(&StorageGetRequest {
                    keys: batch
                        .iter()
                        .map(|album| format!("{PREFIX}{}", album_id(album)))
                        .collect(),
                })
                .await?;
            for album in batch {
                let id = album_id(album);
                let reference = self.pending.get(&id).cloned().or_else(|| {
                    existing
                        .items
                        .get(&format!("{PREFIX}{id}"))
                        .cloned()
                        .and_then(|value| serde_json::from_value::<Reference>(value).ok())
                });
                if let Some(Reference::Album { album: previous }) = reference
                    && album_id(&previous) == id
                {
                    fill_album(album, &previous);
                }
            }
        }
        Ok(())
    }

    pub async fn flush(&self, host: &HostClient) -> ApiResult<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let existing = host
            .storage_get(&StorageGetRequest {
                keys: self
                    .pending
                    .keys()
                    .map(|id| format!("{PREFIX}{id}"))
                    .collect(),
            })
            .await?;
        let mut items = Vec::new();
        for (id, reference) in &self.pending {
            let key = format!("{PREFIX}{id}");
            let mut value = serde_json::to_value(reference).map_err(|_| ApiError::upstream())?;
            // 普通曲目摘要不覆盖已经得到的头像、封面、发行时间或计数。
            // 并发不同摘要的后写覆盖只影响附属元数据，不改变哈希的定位身份。
            if let Some(old) = existing.items.get(&key)
                && serde_json::from_value::<Reference>(old.clone())
                    .ok()
                    .is_some_and(|reference| reference.id() == *id)
            {
                fill_missing(&mut value, old);
            }
            if existing.items.get(&key) != Some(&value) {
                let item = StoragePutItem {
                    key,
                    value,
                    ttl_ms: None,
                };
                item.validate()
                    .map_err(|_| ApiError::new(0, "歌手或专辑引用超过私有存储上限"))?;
                items.push(item);
            }
            if self.searched.contains(id) {
                items.push(StoragePutItem {
                    key: format!("search/v1/{id}"),
                    value: serde_json::to_value(reference).map_err(|_| ApiError::upstream())?,
                    ttl_ms: None,
                });
            }
        }
        // 不让一次大歌单的引用积累突破 8 MiB 的宿主请求体上限。
        for batch in items.chunks(64) {
            host.storage_put(&StoragePutRequest {
                items: batch.to_vec(),
            })
            .await?;
        }
        Ok(())
    }
}

fn fill_album(album: &mut AlbumRef, previous: &AlbumRef) {
    album.artist_id = album
        .artist_id
        .take()
        .or_else(|| previous.artist_id.clone());
    album.cover = album.cover.take().or_else(|| previous.cover.clone());
    album.publish_time = album.publish_time.or(previous.publish_time);
    album.track_count = album.track_count.or(previous.track_count);
}

fn fill_missing(value: &mut Value, old: &Value) {
    if let (Value::Object(value), Value::Object(old)) = (value, old) {
        for (key, item) in value.iter_mut() {
            if let Some(previous) = old.get(key) {
                if item.is_null() {
                    *item = previous.clone();
                } else {
                    fill_missing(item, previous);
                }
            }
        }
    }
}

/// 同平台原始 ID 是首选身份；没有原始 ID 时用完整名字（专辑另加歌手）。
/// 身份字段按 JSON 数组编码，避免分隔符歧义；整个 SHA-256 不截断。
pub(crate) fn artist_id(artist: &ArtistRef) -> String {
    let identity = match artist
        .id
        .as_deref()
        .filter(|id| !id.is_empty() && *id != "0")
    {
        Some(id) => serde_json::json!(["artist", 1, artist.platform, "id", id]),
        None => serde_json::json!(["artist", 1, artist.platform, "name", artist.name]),
    };
    hash_id("ar-", &identity)
}

pub(crate) fn album_id(album: &AlbumRef) -> String {
    let identity = match album
        .id
        .as_deref()
        .filter(|id| !id.is_empty() && *id != "0")
    {
        Some(id) => serde_json::json!(["album", 1, album.platform, "id", id]),
        None => serde_json::json!(["album", 1, album.platform, "name", album.name, album.artist]),
    };
    hash_id("al-", &identity)
}

fn hash_id(prefix: &str, identity: &Value) -> String {
    format!(
        "{prefix}{}",
        URL_SAFE_NO_PAD.encode(Sha256::digest(identity.to_string().as_bytes()))
    )
}

fn valid_id(id: &str) -> bool {
    id.len() == 46
        && (id.starts_with("ar-") || id.starts_with("al-"))
        && id[3..]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(crate) fn track_id(id: &str) -> ApiResult<()> {
    let parts = id
        .strip_prefix("tr-")
        .and_then(|suffix| suffix.split_once('-'));
    if parts.is_some_and(|(platform, key)| {
        lxsc_proto::validate_platform_id(platform) && lxsc_proto::validate_track_key(key)
    }) {
        Ok(())
    } else {
        Err(ApiError::invalid(
            "曲目 ID 必须是有效的 tr-<platform>-<key>",
        ))
    }
}

pub(crate) fn remote_id<'a>(id: &'a str, kind: &str) -> ApiResult<(&'a str, &'a str)> {
    id.strip_prefix(kind)
        .and_then(|suffix| suffix.split_once('-'))
        .filter(|(platform, key)| {
            lxsc_proto::validate_platform_id(platform)
                && lxsc_proto::validate_track_key(key)
                && *key != "0"
        })
        .ok_or_else(ApiError::not_found)
}

pub(crate) fn artist_page(id: &str, page: u32) -> String {
    format!("ap-{}-{page}", &id[3..])
}

pub(crate) fn parse_artist_page(id: &str) -> ApiResult<(String, u32)> {
    let (digest, page) = id
        .strip_prefix("ap-")
        .and_then(|suffix| suffix.rsplit_once('-'))
        .ok_or_else(ApiError::not_found)?;
    let artist = format!("ar-{digest}");
    let page = page
        .parse::<u32>()
        .ok()
        .filter(|page| *page > 0 && *page <= 10_000)
        .ok_or_else(ApiError::not_found)?;
    if !valid_id(&artist) {
        return Err(ApiError::not_found());
    }
    Ok((artist, page))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 同请求内摘要不覆盖完整歌手专辑的附属元数据() {
        let artist: ArtistRef = serde_json::from_value(serde_json::json!({
            "platform":"wy","id":"artist","name":"歌手","avatar":"https://cover.invalid/artist","albumCount":8
        })).unwrap();
        let album: AlbumRef = serde_json::from_value(serde_json::json!({
            "platform":"wy","id":"album","name":"专辑","artist":"歌手","artistId":"artist","cover":"https://cover.invalid/album","publishTime":1_600_000_000_000i64,"trackCount":12
        })).unwrap();
        let mut ids = IdMap::default();
        let artist_id = ids.artist(&artist);
        let album_id = ids.album(&album);
        let mut brief = artist.clone();
        brief.avatar = None;
        brief.album_count = None;
        assert_eq!(ids.artist(&brief), artist_id);
        let mut brief = album.clone();
        brief.artist_id = None;
        brief.cover = None;
        brief.publish_time = None;
        brief.track_count = None;
        assert_eq!(ids.album(&brief), album_id);
        match &ids.pending[&artist_id] {
            Reference::Artist { artist: remembered } => assert_eq!(remembered, &artist),
            _ => panic!("歌手映射的类型不正确"),
        }
        match &ids.pending[&album_id] {
            Reference::Album { album: remembered } => assert_eq!(remembered, &album),
            _ => panic!("专辑映射的类型不正确"),
        }
    }

    #[test]
    fn 确定性身份区分平台实体与无原始标识的完整名字() {
        let mut artist: ArtistRef =
            serde_json::from_value(serde_json::json!({"platform":"wy","id":"id","name":"旧名"}))
                .unwrap();
        let original = artist_id(&artist);
        artist.name = "新名".into();
        artist.avatar = Some("https://cover.invalid/new".into());
        assert_eq!(artist_id(&artist), original);
        artist.platform = "tx".into();
        assert_ne!(artist_id(&artist), original);
        artist.id = None;
        let named = artist_id(&artist);
        artist.name.push('曲');
        assert_ne!(artist_id(&artist), named);
        let mut album: AlbumRef = serde_json::from_value(
            serde_json::json!({"platform":"wy","name":"专辑","artist":"歌手"}),
        )
        .unwrap();
        let first = album_id(&album);
        album.artist.push('二');
        assert_ne!(album_id(&album), first);
        assert_eq!(first.len(), 46);
        assert!(valid_id(&first));
        assert!(!valid_id("al-short"));
    }
}
