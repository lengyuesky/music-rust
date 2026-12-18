//! <data_dir>/covers 的有界磁盘 LRU：16 MiB / 512 项、15 分钟新鲜期、24 小时旧图兜底。
//! URL 只参与 SHA-256 键，不写入文件名或元数据。原子落盘及索引更新在同一个阻塞任务内
//! 完成，即使等待 future 被取消也不会留下未计入容量的成功写入。

use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use lxsc_outbound::Bytes;
use serde::{Deserialize, Serialize};

use crate::db::now_ms;

use super::{
    CoverFailure,
    image::{
        CoverImage, ImageOrigin, MAX_COVER_BYTES, digest, from_timestamp_ms, known_content_type,
        timestamp_ms,
    },
};

const CACHE_BYTES: u64 = 16 << 20;
const CACHE_ENTRIES: usize = 512;
const FRESH_MS: i64 = 15 * 60 * 1000;
const STALE_MS: i64 = 24 * 60 * 60 * 1000;
const MAX_META_BYTES: u64 = 2048;

#[derive(Clone)]
pub(crate) struct DiskCache {
    inner: Arc<Mutex<DiskState>>,
}

pub(crate) struct CachedImage {
    pub(crate) image: CoverImage,
    pub(crate) fresh: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct Metadata {
    length: u64,
    hash: String,
    content_type: String,
    etag: Option<String>,
    last_modified_ms: Option<u64>,
    origin: ImageOrigin,
    fetched_at: i64,
    last_used_at: i64,
}

struct Entry {
    metadata: Metadata,
    used: u64,
}

struct DiskState {
    directory: PathBuf,
    entries: HashMap<String, Entry>,
    initialized: bool,
    bytes: u64,
    clock: u64,
    max_bytes: u64,
    max_entries: usize,
}

impl DiskCache {
    pub(crate) fn new(directory: PathBuf) -> Self {
        Self {
            inner: Arc::new(Mutex::new(DiskState {
                directory,
                entries: HashMap::new(),
                initialized: false,
                bytes: 0,
                clock: 0,
                max_bytes: CACHE_BYTES,
                max_entries: CACHE_ENTRIES,
            })),
        }
    }

    pub(crate) async fn get(&self, key: String) -> Result<Option<CachedImage>, CoverFailure> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || {
            inner.lock().map_err(|_| CoverFailure::Cache)?.get(&key)
        })
        .await
        .map_err(|_| CoverFailure::Cache)?
    }

    pub(crate) async fn put(&self, key: String, image: CoverImage) -> Result<(), CoverFailure> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || {
            inner
                .lock()
                .map_err(|_| CoverFailure::Cache)?
                .put(key, image)
        })
        .await
        .map_err(|_| CoverFailure::Cache)?
    }
}

fn owned_key(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn read_bounded(path: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > limit {
        return Err(std::io::Error::other("缓存文件无效或超出上限"));
    }
    let mut bytes = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(std::io::Error::other("缓存文件超出上限"));
    }
    Ok(bytes)
}

fn atomic_write(directory: &Path, destination: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut file = tempfile::Builder::new()
        .prefix(".cover-")
        .tempfile_in(directory)?;
    file.write_all(data)?;
    file.flush()?;
    file.persist(destination).map_err(|error| error.error)?;
    Ok(())
}

impl DiskState {
    fn path(&self, key: &str, extension: &str) -> PathBuf {
        self.directory.join(format!("{key}.{extension}"))
    }

    fn remove(&mut self, key: &str) {
        if let Some(entry) = self.entries.remove(key) {
            self.bytes -= entry.metadata.length;
        }
        let _ = fs::remove_file(self.path(key, "img"));
        let _ = fs::remove_file(self.path(key, "json"));
    }

    fn prune(&mut self) {
        let now = now_ms();
        let expired: Vec<_> = self
            .entries
            .iter()
            .filter(|(_, entry)| {
                now >= entry
                    .metadata
                    .fetched_at
                    .saturating_add(FRESH_MS + STALE_MS)
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in expired {
            self.remove(&key);
        }
        while self.bytes > self.max_bytes || self.entries.len() > self.max_entries {
            let Some(key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            self.remove(&key);
        }
    }

    fn initialize(&mut self) -> Result<(), CoverFailure> {
        if self.initialized {
            return Ok(());
        }
        fs::create_dir_all(&self.directory).map_err(|_| CoverFailure::Cache)?;
        let info = fs::symlink_metadata(&self.directory).map_err(|_| CoverFailure::Cache)?;
        if !info.is_dir() || info.file_type().is_symlink() {
            return Err(CoverFailure::Cache);
        }
        fs::set_permissions(&self.directory, fs::Permissions::from_mode(0o700))
            .map_err(|_| CoverFailure::Cache)?;
        let mut loaded = Vec::new();
        let now = now_ms();
        for entry in fs::read_dir(&self.directory).map_err(|_| CoverFailure::Cache)? {
            let entry = entry.map_err(|_| CoverFailure::Cache)?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if name.starts_with(".cover-") {
                let _ = fs::remove_file(entry.path());
                continue;
            }
            let Some(key) = name.strip_suffix(".json").filter(|key| owned_key(key)) else {
                continue;
            };
            let metadata = read_bounded(&entry.path(), MAX_META_BYTES)
                .ok()
                .and_then(|data| serde_json::from_slice::<Metadata>(&data).ok());
            let valid = metadata.as_ref().is_some_and(|metadata| {
                metadata.length > 0
                    && metadata.length <= MAX_COVER_BYTES as u64
                    && owned_key(&metadata.hash)
                    && known_content_type(&metadata.content_type).is_some()
                    && metadata.fetched_at <= now.saturating_add(60_000)
                    && !matches!(
                        metadata.origin,
                        ImageOrigin::Placeholder | ImageOrigin::Stale
                    )
                    && metadata
                        .etag
                        .as_ref()
                        .is_none_or(|v| v.len() <= 260 && !v.chars().any(char::is_control))
                    && fs::symlink_metadata(self.path(key, "img")).is_ok_and(|data| {
                        data.is_file()
                            && !data.file_type().is_symlink()
                            && data.len() == metadata.length
                    })
            });
            if valid {
                loaded.push((key.to_owned(), metadata.expect("已检查元数据")));
            } else {
                self.remove(key);
            }
        }
        loaded.sort_by(|(ka, a), (kb, b)| {
            a.last_used_at.cmp(&b.last_used_at).then_with(|| ka.cmp(kb))
        });
        for (key, metadata) in loaded {
            self.clock += 1;
            self.bytes += metadata.length;
            self.entries.insert(
                key,
                Entry {
                    metadata,
                    used: self.clock,
                },
            );
        }
        // 崩溃发生在图片和元数据的两次原子替换之间时，孤立图片在启动时回收。
        for entry in fs::read_dir(&self.directory).map_err(|_| CoverFailure::Cache)? {
            let entry = entry.map_err(|_| CoverFailure::Cache)?;
            let name = entry.file_name();
            if let Some(key) = name
                .to_str()
                .and_then(|name| name.strip_suffix(".img"))
                .filter(|key| owned_key(key))
                && !self.entries.contains_key(key)
            {
                let _ = fs::remove_file(entry.path());
            }
        }
        self.prune();
        self.initialized = true;
        Ok(())
    }

    fn get(&mut self, key: &str) -> Result<Option<CachedImage>, CoverFailure> {
        if !owned_key(key) {
            return Err(CoverFailure::Cache);
        }
        self.initialize()?;
        let Some(metadata) = self.entries.get(key).map(|entry| entry.metadata.clone()) else {
            return Ok(None);
        };
        let now = now_ms();
        if now >= metadata.fetched_at.saturating_add(FRESH_MS + STALE_MS) {
            self.remove(key);
            return Ok(None);
        }
        let data = read_bounded(&self.path(key, "img"), MAX_COVER_BYTES as u64).ok();
        let Some(data) = data
            .filter(|data| data.len() as u64 == metadata.length && digest(data) == metadata.hash)
        else {
            self.remove(key);
            return Ok(None);
        };
        self.clock += 1;
        if let Some(entry) = self.entries.get_mut(key) {
            entry.used = self.clock;
            entry.metadata.last_used_at = now;
            if let Ok(data) = serde_json::to_vec(&entry.metadata) {
                let _ = atomic_write(&self.directory, &self.path(key, "json"), &data);
            }
        }
        Ok(Some(CachedImage {
            fresh: now < metadata.fetched_at.saturating_add(FRESH_MS),
            image: CoverImage {
                data: Bytes::from(data),
                content_type: known_content_type(&metadata.content_type).expect("已检查 MIME"),
                etag: metadata.etag,
                last_modified: metadata.last_modified_ms.and_then(from_timestamp_ms),
                origin: metadata.origin,
            },
        }))
    }

    fn put(&mut self, key: String, image: CoverImage) -> Result<(), CoverFailure> {
        if !owned_key(&key) {
            return Err(CoverFailure::Cache);
        }
        self.initialize()?;
        if image.data.is_empty()
            || image.data.len() as u64 > self.max_bytes
            || image.data.len() > MAX_COVER_BYTES
            || matches!(image.origin, ImageOrigin::Placeholder | ImageOrigin::Stale)
        {
            return Ok(());
        }
        let now = now_ms();
        let metadata = Metadata {
            length: image.data.len() as u64,
            hash: digest(&image.data),
            content_type: image.content_type.into(),
            etag: image.etag,
            last_modified_ms: image.last_modified.and_then(timestamp_ms),
            origin: image.origin,
            fetched_at: now,
            last_used_at: now,
        };
        let encoded = serde_json::to_vec(&metadata).map_err(|_| CoverFailure::Cache)?;
        let result = atomic_write(&self.directory, &self.path(&key, "img"), &image.data)
            .and_then(|()| atomic_write(&self.directory, &self.path(&key, "json"), &encoded));
        if result.is_err() {
            self.remove(&key);
            return Err(CoverFailure::Cache);
        }
        if let Some(old) = self.entries.remove(&key) {
            self.bytes -= old.metadata.length;
        }
        self.clock += 1;
        self.bytes += metadata.length;
        self.entries.insert(
            key,
            Entry {
                metadata,
                used: self.clock,
            },
        );
        self.prune();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coverart::image::{placeholder_bytes, prepare_image};

    fn image() -> CoverImage {
        prepare_image(placeholder_bytes(), ImageOrigin::Original, None, None, None).unwrap()
    }

    #[tokio::test]
    async fn 磁盘缓存跨服务重启命中且损坏数据不交付() {
        let directory = tempfile::tempdir().unwrap();
        let key = digest("地址不落盘".as_bytes());
        let cache = DiskCache::new(directory.path().to_owned());
        let original = image();
        cache.put(key.clone(), original.clone()).await.unwrap();
        drop(cache);
        let cache = DiskCache::new(directory.path().to_owned());
        let hit = cache.get(key.clone()).await.unwrap().unwrap();
        assert!(hit.fresh);
        assert_eq!(hit.image.data, original.data);
        fs::write(
            directory.path().join(format!("{key}.img")),
            "损坏图片".as_bytes(),
        )
        .unwrap();
        assert!(cache.get(key).await.unwrap().is_none());
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn 缓存同时执行字节和条目预算并按最近使用淘汰() {
        for by_bytes in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let cache = DiskCache::new(directory.path().to_owned());
            let picture = image();
            {
                let mut state = cache.inner.lock().unwrap();
                if by_bytes {
                    state.max_bytes = picture.data.len() as u64 * 2;
                } else {
                    state.max_entries = 2;
                }
            }
            let (a, b, c) = (digest(b"a"), digest(b"b"), digest(b"c"));
            cache.put(a.clone(), picture.clone()).await.unwrap();
            cache.put(b.clone(), picture.clone()).await.unwrap();
            cache.get(a.clone()).await.unwrap().unwrap();
            cache.put(c.clone(), picture.clone()).await.unwrap();
            assert!(cache.get(a).await.unwrap().is_some());
            assert!(cache.get(b).await.unwrap().is_none());
            assert!(cache.get(c).await.unwrap().is_some());
            let state = cache.inner.lock().unwrap();
            assert!(state.bytes <= state.max_bytes && state.entries.len() <= state.max_entries);
        }
    }

    #[tokio::test]
    async fn 新鲜期限不因命中续期且旧图一天后删除() {
        let directory = tempfile::tempdir().unwrap();
        let cache = DiskCache::new(directory.path().to_owned());
        let key = digest(b"stale");
        cache.put(key.clone(), image()).await.unwrap();
        {
            let mut state = cache.inner.lock().unwrap();
            state.entries.get_mut(&key).unwrap().metadata.fetched_at = now_ms() - FRESH_MS - 1;
        }
        assert!(!cache.get(key.clone()).await.unwrap().unwrap().fresh);
        {
            let mut state = cache.inner.lock().unwrap();
            state.entries.get_mut(&key).unwrap().metadata.fetched_at =
                now_ms() - FRESH_MS - STALE_MS - 1;
        }
        assert!(cache.get(key).await.unwrap().is_none());
    }
}
