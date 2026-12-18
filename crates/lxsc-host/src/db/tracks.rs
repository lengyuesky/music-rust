//! 曲目临时缓存、长期落库、资料库搜索与榜单快照；所有多语句操作共用核心事务入口。

use std::collections::HashMap;

use anyhow::{Context, Result, ensure};
use lxsc_proto::{Lyrics, Page, Track};
use rusqlite::{OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};

use super::Db;

pub(crate) const TRACK_WINDOW_MS: i64 = 60 * 60 * 1000;
pub(crate) const BOARD_MAX_AGE_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// 写路径在异步预检时取得完整元数据，再移进自己的写事务，期间不再访问平台或等待缓存。
/// 缺失曲目由 Catalog 的预检统一报告；预检成功后，即使临时缓存到期也不会丢失元数据。
#[derive(Debug, Clone)]
pub struct PreparedTracks {
    pub(crate) items: Vec<Track>,
    pub(crate) at: i64,
}

impl PreparedTracks {
    pub fn items(&self) -> &[Track] {
        &self.items
    }

    /// 与歌单、收藏等写操作使用同一个 Transaction；外层失败时曲目与资料库一起回滚。
    pub fn persist_in(&self, tx: &Transaction<'_>) -> Result<()> {
        persist_tracks(tx, &self.items, self.at)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardSnapshot {
    pub board_id: String,
    pub name: String,
    pub track_ids: Vec<String>,
    pub content_hash: String,
    pub duration_ms: u64,
    pub updated_at: i64,
    pub refreshed_at: i64,
}

fn track_json(track: &Track) -> Result<String> {
    track.validate()?;
    ensure!(
        track.id.as_deref() == Some(track.host_id().as_str()),
        "落库曲目缺少宿主标识"
    );
    ensure!(track.extra.is_some(), "落库曲目缺少平台附带数据");
    ensure!(
        track.duration_ms <= i64::MAX as u64,
        "曲目时长超出数据库范围"
    );
    Ok(serde_json::to_string(track)?)
}

fn decode_track(json: String) -> Result<Track> {
    let track: Track = serde_json::from_str(&json).context("数据库曲目 JSON 无效")?;
    track_json(&track)?;
    Ok(track)
}

fn persist_tracks(tx: &Transaction<'_>, tracks: &[Track], at: i64) -> Result<()> {
    let mut statement = tx.prepare_cached(
        "INSERT INTO tracks(id, platform, key, name, artists, album, duration_ms, json, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(id) DO UPDATE SET name=excluded.name, artists=excluded.artists,
         album=excluded.album, duration_ms=excluded.duration_ms, json=excluded.json,
         updated_at=excluded.updated_at",
    )?;
    for track in tracks {
        let json = track_json(track)?;
        let artists = track
            .artists
            .iter()
            .map(|artist| artist.name.as_str())
            .collect::<Vec<_>>()
            .join("、");
        statement.execute(params![
            track.id,
            track.platform,
            track.key,
            track.name,
            artists,
            track.album.as_ref().map(|album| album.name.as_str()),
            i64::try_from(track.duration_ms)?,
            json,
            at,
        ])?;
    }
    Ok(())
}

fn local_tracks(tx: &Transaction<'_>, ids: &[String], at: i64) -> Result<Vec<Track>> {
    // IDs are queried in bounded batches; results are reconstructed in input order below.
    let unique = ids
        .iter()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    let unique = unique.into_iter().collect::<Vec<_>>();
    let mut found = HashMap::<String, Track>::new();
    for batch in unique.chunks(200) {
        let placeholders = vec!["?"; batch.len()].join(",");
        let sql = format!(
            "SELECT id,json FROM catalog_track_cache WHERE id IN ({placeholders}) AND expires_at>?{}",
            batch.len() + 1
        );
        let mut values = batch
            .iter()
            .cloned()
            .map(rusqlite::types::Value::Text)
            .collect::<Vec<_>>();
        values.push(at.into());
        let mut statement = tx.prepare(&sql)?;
        let rows = statement.query_map(rusqlite::params_from_iter(values), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (id, json) = row?;
            found.insert(id, decode_track(json)?);
        }
    }
    let missing = unique
        .iter()
        .filter(|id| !found.contains_key(*id))
        .cloned()
        .collect::<Vec<_>>();
    for batch in missing.chunks(200) {
        let placeholders = vec!["?"; batch.len()].join(",");
        let sql = format!("SELECT id,json FROM tracks WHERE id IN ({placeholders})");
        let mut statement = tx.prepare(&sql)?;
        let rows = statement.query_map(rusqlite::params_from_iter(batch.iter()), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (id, json) = row?;
            found.insert(id, decode_track(json)?);
        }
    }
    let mut items = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(track) = found.get(id) {
            ensure!(
                track.id.as_deref() == Some(id.as_str()),
                "数据库曲目标识与索引不一致"
            );
            items.push(track.clone());
        }
    }
    Ok(items)
}

impl Db {
    /// 刷新返回窗口，不把浏览结果写入长期 tracks 或 FTS；缓存超过一小时后按时间清理。
    pub(crate) async fn cache_catalog_tracks(&self, tracks: Vec<Track>, at: i64) -> Result<()> {
        if tracks.is_empty() {
            return Ok(());
        }
        self.main_write_tx(move |tx| {
            tx.execute("DELETE FROM catalog_track_cache WHERE expires_at<=?1", [at])?;
            let mut statement = tx.prepare_cached(
                "INSERT INTO catalog_track_cache(id, json, expires_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(id) DO UPDATE SET json=excluded.json, expires_at=max(catalog_track_cache.expires_at, excluded.expires_at)",
            )?;
            for track in tracks {
                statement.execute(params![
                    track.id,
                    track_json(&track)?,
                    at.saturating_add(TRACK_WINDOW_MS)
                ])?;
            }
            Ok(())
        })
        .await
    }

    pub(crate) async fn catalog_tracks_at(&self, ids: Vec<String>, at: i64) -> Result<Vec<Track>> {
        self.main_read_tx(move |tx| local_tracks(tx, &ids, at))
            .await
    }

    /// 永久保存完整 Track（含 extra）；建议资料库使用 PreparedTracks::persist_in 组合事务。
    pub async fn upsert_tracks(&self, tracks: Vec<Track>) -> Result<()> {
        let at = super::now_ms();
        self.main_write_tx(move |tx| persist_tracks(tx, &tracks, at))
            .await
    }

    /// 基于 tracks_fts 的本地分页搜索。短词/通配符退回 LIKE，三字以上用 FTS 缩小候选再校验 LIKE。
    /// 这里只搜长期 tracks，不把临时浏览缓存误当资料库；结果保留 extra，协议层自行去除。
    pub async fn search_tracks(&self, query: &str, limit: u32, offset: u64) -> Result<Page<Track>> {
        self.search_tracks_scoped(None, query, limit, offset, true)
            .await
    }

    pub async fn search_tracks_fast(
        &self,
        query: &str,
        limit: u32,
        offset: u64,
        include_total: bool,
    ) -> Result<Page<Track>> {
        self.search_tracks_scoped(None, query, limit, offset, include_total)
            .await
    }

    /// H5 先确定用户可读的曲目 ID，再在 SQL 内过滤；总数和分页都只针对这个集合。
    pub async fn search_tracks_in(
        &self,
        ids: &[String],
        query: &str,
        limit: u32,
        offset: u64,
    ) -> Result<Page<Track>> {
        self.search_tracks_scoped(Some(ids.to_vec()), query, limit, offset, true)
            .await
    }

    pub async fn search_tracks_in_fast(
        &self,
        ids: &[String],
        query: &str,
        limit: u32,
        offset: u64,
        include_total: bool,
    ) -> Result<Page<Track>> {
        self.search_tracks_scoped(Some(ids.to_vec()), query, limit, offset, include_total)
            .await
    }

    async fn search_tracks_scoped(
        &self,
        scope: Option<Vec<String>>,
        query: &str,
        limit: u32,
        offset: u64,
        include_total: bool,
    ) -> Result<Page<Track>> {
        let query = query.trim().to_owned();
        ensure!(
            query.len() <= 1024 && !query.contains('\0'),
            "本地搜索词无效"
        );
        let offset = i64::try_from(offset).context("本地搜索偏移超出范围")?;
        self.main_read_tx(move |tx| {
            let mut filter = String::new();
            let mut args = Vec::<rusqlite::types::Value>::new();
            if let Some(ids) = scope {
                filter.push_str(" WHERE id IN (SELECT value FROM json_each(?))");
                args.push(serde_json::to_string(&ids)?.into());
            }
            if !query.is_empty() {
                filter.push_str(if filter.is_empty() { " WHERE " } else { " AND " });
                if query.chars().count() >= 3 && !query.contains(['%', '_']) {
                    filter.push_str(
                        "id IN (SELECT k.track_id FROM tracks_fts JOIN track_fts_keys k ON k.id=tracks_fts.rowid WHERE tracks_fts MATCH ?) AND ",
                    );
                    args.push(format!("\"{}\"", query.replace('"', "\"\"")).into());
                }
                filter.push_str("(name LIKE ? OR artists LIKE ? OR album LIKE ?)");
                for _ in 0..3 {
                    args.push(format!("%{query}%").into());
                }
            }
            args.push(i64::from(limit.saturating_add(1)).into());
            args.push(offset.into());
            let mut statement = tx.prepare(&format!(
                "SELECT json FROM tracks{filter} ORDER BY updated_at DESC, id LIMIT ? OFFSET ?"
            ))?;
            let jsons = statement
                .query_map(rusqlite::params_from_iter(&args), |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let has_more = jsons.len() > limit as usize;
            let mut jsons = jsons;
            if has_more { jsons.truncate(limit as usize); }
            let items = jsons.into_iter().map(decode_track).collect::<Result<Vec<_>>>()?;
            let total = if has_more {
                if include_total {
                    let count: i64 = tx.query_row(
                        &format!("SELECT count(*) FROM tracks{filter}"),
                        rusqlite::params_from_iter(&args[..args.len() - 2]),
                        |row| row.get(0),
                    )?;
                    Some(u64::try_from(count)?)
                } else {
                    None
                }
            } else if items.is_empty() && offset > 0 {
                if include_total {
                    let count: i64 = tx.query_row(
                        &format!("SELECT count(*) FROM tracks{filter}"),
                        rusqlite::params_from_iter(&args[..args.len() - 2]),
                        |row| row.get(0),
                    )?;
                    Some(u64::try_from(count)?)
                } else {
                    None
                }
            } else {
                Some((offset as u64).saturating_add(items.len() as u64))
            };
            Ok(Page { has_more, items, total })
        })
        .await
    }

    /// 歌词按名定位时优先最近返回的曲目，随后长期曲目；只读本地，不触发搜索。
    pub(crate) async fn lyric_track_candidates(&self, title: &str, at: i64) -> Result<Vec<Track>> {
        let title = title.trim().to_owned();
        self.main_read_tx(move |tx| {
            let mut statement = tx.prepare(
                "SELECT json FROM catalog_track_cache WHERE expires_at>?1 AND trim(json_extract(json, '$.name')) LIKE ?2
                 ORDER BY expires_at DESC, id LIMIT 100",
            )?;
            let jsons = statement.query_map(params![at, title], |row| row.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            jsons.into_iter().map(decode_track).collect()
        }).await
    }

    /// 歌手/专辑与封面只读取已见元数据；不会为了一个引用扫描完整远端目录。
    pub(crate) async fn catalog_reference_tracks(
        &self,
        platform: &str,
        artist: bool,
        id: Option<&str>,
        name: &str,
        at: i64,
    ) -> Result<Vec<Track>> {
        let (platform, id, name) = (platform.to_owned(), id.map(str::to_owned), name.to_owned());
        self.main_read_tx(move |tx| {
            let filter = if artist {
                "EXISTS (SELECT 1 FROM json_each(c.json, '$.artists') a WHERE (?3 IS NOT NULL AND json_extract(a.value, '$.id')=?3) OR json_extract(a.value, '$.name')=?4 COLLATE NOCASE)"
            } else {
                "((?3 IS NOT NULL AND json_extract(c.json, '$.album.id')=?3) OR json_extract(c.json, '$.album.name')=?4 COLLATE NOCASE)"
            };
            let sql = format!(
                "SELECT c.json FROM (SELECT json, expires_at AS touched FROM catalog_track_cache WHERE expires_at>?1
                 UNION ALL SELECT json, updated_at AS touched FROM tracks) c WHERE json_extract(c.json, '$.platform')=?2 AND {filter}
                 ORDER BY c.touched DESC LIMIT 1000"
            );
            let mut statement = tx.prepare(&sql)?;
            let jsons = statement.query_map(params![at, platform, id, name], |row| row.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            let mut seen = std::collections::HashSet::new();
            let mut tracks = Vec::new();
            for json in jsons {
                let track = decode_track(json)?;
                if seen.insert(track.host_id()) { tracks.push(track); }
            }
            Ok(tracks)
        }).await
    }

    pub(crate) async fn catalog_lyric_at(
        &self,
        track_id: &str,
        config_key: &str,
        at: i64,
    ) -> Result<Option<Lyrics>> {
        let (track_id, config_key) = (track_id.to_owned(), config_key.to_owned());
        self.main_read_tx(move |tx| {
            let json: Option<String> = tx.query_row(
                "SELECT json FROM catalog_lyrics WHERE track_id=?1 AND config_key=?2 AND expires_at>?3",
                params![track_id, config_key, at], |row| row.get(0),
            ).optional()?;
            json.map(|json| Ok(serde_json::from_str(&json)?)).transpose()
        }).await
    }

    pub(crate) async fn cache_catalog_lyric(
        &self,
        track_id: String,
        config_key: String,
        lyrics: Lyrics,
        at: i64,
    ) -> Result<()> {
        self.main_write_tx(move |tx| {
            lyrics.validate()?;
            tx.execute("DELETE FROM catalog_lyrics WHERE expires_at<=?1", [at])?;
            tx.execute(
                "INSERT INTO catalog_lyrics(track_id, config_key, json, expires_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(track_id, config_key) DO UPDATE SET json=excluded.json, expires_at=excluded.expires_at",
                params![track_id, config_key, serde_json::to_string(&lyrics)?, at.saturating_add(6 * TRACK_WINDOW_MS)],
            )?;
            Ok(())
        }).await
    }

    /// 整榜与曲目在一个事务里保存，读取快照永远不会看到只有 ID 而没有元数据的半成品。
    pub(crate) async fn put_board_snapshot(
        &self,
        board_id: String,
        name: String,
        tracks: Vec<Track>,
        at: i64,
    ) -> Result<BoardSnapshot> {
        ensure!(!tracks.is_empty(), "空榜单不得保存快照");
        self.main_write_tx(move |tx| {
            persist_tracks(tx, &tracks, at)?;
            let track_ids = tracks.iter().map(Track::host_id).collect::<Vec<_>>();
            let duration_ms = tracks.iter().try_fold(0u64, |total, track| total.checked_add(track.duration_ms).context("榜单总时长溢出"))?;
            let json = serde_json::to_string(&tracks)?;
            let content_hash = hex::encode(Sha256::digest(json.as_bytes()));
            let updated_at: i64 = tx.query_row(
                "INSERT INTO board_snapshots(board_id, name, track_ids, json, content_hash, duration_ms, updated_at, refreshed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7) ON CONFLICT(board_id) DO UPDATE SET
                 updated_at=CASE WHEN board_snapshots.content_hash=excluded.content_hash AND board_snapshots.name=excluded.name
                     THEN board_snapshots.updated_at ELSE excluded.updated_at END,
                 name=excluded.name, track_ids=excluded.track_ids, json=excluded.json, content_hash=excluded.content_hash,
                 duration_ms=excluded.duration_ms, refreshed_at=excluded.refreshed_at RETURNING updated_at",
                params![board_id, name, serde_json::to_string(&track_ids)?, json, content_hash, i64::try_from(duration_ms)?, at],
                |row| row.get(0),
            )?;
            Ok(BoardSnapshot { board_id, name, track_ids, content_hash, duration_ms, updated_at, refreshed_at: at })
        }).await
    }

    pub(crate) async fn board_snapshots_at(&self, at: i64) -> Result<Vec<BoardSnapshot>> {
        self.main_read_tx(move |tx| {
            let mut statement = tx.prepare(
                "SELECT board_id, name, track_ids, content_hash, duration_ms, updated_at, refreshed_at FROM board_snapshots
                 WHERE refreshed_at>=?1 ORDER BY board_id",
            )?;
            let rows = statement.query_map([at.saturating_sub(BOARD_MAX_AGE_MS)], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, String>(3)?, row.get::<_, i64>(4)?, row.get::<_, i64>(5)?, row.get::<_, i64>(6)?))
            })?.collect::<rusqlite::Result<Vec<_>>>()?;
            rows.into_iter().map(|(board_id, name, ids, content_hash, duration_ms, updated_at, refreshed_at)| {
                Ok(BoardSnapshot { board_id, name, track_ids: serde_json::from_str(&ids)?, content_hash, duration_ms: u64::try_from(duration_ms)?, updated_at, refreshed_at })
            }).collect()
        }).await
    }

    pub(crate) async fn board_snapshot_tracks(
        &self,
        board_id: &str,
        at: i64,
    ) -> Result<Option<(BoardSnapshot, Vec<Track>)>> {
        let board_id = board_id.to_owned();
        self.main_read_tx(move |tx| {
            let row = tx.query_row(
                "SELECT name, track_ids, content_hash, duration_ms, updated_at, refreshed_at, json FROM board_snapshots WHERE board_id=?1 AND refreshed_at>=?2",
                params![board_id, at.saturating_sub(BOARD_MAX_AGE_MS)],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, i64>(3)?, row.get::<_, i64>(4)?, row.get::<_, i64>(5)?, row.get::<_, String>(6)?)),
            ).optional()?;
            let Some((name, ids, content_hash, duration_ms, updated_at, refreshed_at, json)) = row else { return Ok(None); };
            let duration_ms = u64::try_from(duration_ms)?;
            let ids: Vec<String> = serde_json::from_str(&ids)?;
            if ids.is_empty() { return Ok(None); }
            let tracks: Vec<Track> = serde_json::from_str(&json)?;
            if tracks.len() != ids.len() || tracks.iter().map(Track::host_id).ne(ids.iter().cloned()) { return Ok(None); }
            for track in &tracks { track_json(track)?; }
            ensure!(content_hash == hex::encode(Sha256::digest(json.as_bytes())), "榜单快照内容指纹不一致");
            Ok(Some((BoardSnapshot { board_id, name, track_ids: ids, content_hash, duration_ms, updated_at, refreshed_at }, tracks)))
        }).await
    }
}

#[cfg(test)]
mod local_tracks_tests {
    use super::*;
    use lxsc_proto::TrackArtist;
    use serde_json::json;

    fn track(id: &str, name: &str) -> Track {
        Track {
            id: Some(id.to_owned()),
            platform: "test".into(),
            key: id.strip_prefix("tr-test-").unwrap_or(id).to_owned(),
            name: name.to_owned(),
            artists: vec![TrackArtist {
                name: "artist".into(),
                id: None,
            }],
            album: None,
            duration_ms: 1000,
            cover: None,
            qualities: Vec::new(),
            extra: Some(json!({"source":"test"})),
        }
    }

    #[tokio::test]
    async fn local_tracks_batches_ids_preserves_order_duplicates_and_prefers_fresh_cache()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Db::open(dir.path()).await?;
        let at = 10_000;
        let cached = track("tr-test-000", "cached");
        let tracks = (0..250)
            .map(|i| track(&format!("tr-test-{i:03}"), &format!("name-{i}")))
            .collect::<Vec<_>>();
        db.cache_catalog_tracks(vec![cached], at).await?;
        db.upsert_tracks(vec![track("tr-test-000", "stored")])
            .await?;
        db.upsert_tracks(tracks[1..].to_vec()).await?;
        let mut ids = (0..250)
            .map(|i| format!("tr-test-{i:03}"))
            .collect::<Vec<_>>();
        ids.insert(3, "tr-test-001".into());
        ids.push("tr-test-missing".into());
        let found = db.catalog_tracks_at(ids, at).await?;
        assert_eq!(found.len(), 251);
        assert_eq!(found[0].name, "cached");
        assert_eq!(found[1].id.as_deref(), Some("tr-test-001"));
        assert_eq!(found[2].id.as_deref(), Some("tr-test-002"));
        assert_eq!(found[3].id.as_deref(), Some("tr-test-001"));
        assert_eq!(found[4].id.as_deref(), Some("tr-test-003"));
        assert_eq!(found.last().unwrap().id.as_deref(), Some("tr-test-249"));
        Ok(())
    }
}
