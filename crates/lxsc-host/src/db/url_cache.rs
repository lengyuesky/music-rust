//! 可丢弃的直链缓存；所有读写都核对配置指纹，旧在途结果不能复活已作废的代次。

use anyhow::Result;
use lxsc_proto::Quality;
use rusqlite::{OptionalExtension, params};

use super::Db;

#[derive(Clone)]
pub(crate) struct PlaybackUrl {
    pub track_id: String,
    pub quality: Quality,
    pub url: String,
    pub resolved_quality: Quality,
    pub instance_id: String,
    pub created_at: i64,
    // 0 表示永久。
    pub expires_at: i64,
    pub last_used_at: i64,
}

fn same_generation(tx: &rusqlite::Transaction<'_>, fingerprint: &str) -> Result<bool> {
    Ok(tx
        .query_row(
            "SELECT value FROM cache_meta WHERE key='fingerprint'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .as_deref()
        == Some(fingerprint))
}

impl Db {
    pub(crate) async fn reset_playback_urls(&self, fingerprint: String) -> Result<bool> {
        self.cache_write_tx(move |tx| {
            if same_generation(tx, &fingerprint)? { return Ok(false); }
            tx.execute("DELETE FROM playback_urls", [])?;
            tx.execute("INSERT INTO cache_meta(key,value) VALUES ('fingerprint',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [fingerprint])?;
            Ok(true)
        }).await
    }

    pub(crate) async fn playback_url(
        &self,
        fingerprint: String,
        track_id: String,
        quality: Quality,
        now: i64,
    ) -> Result<Option<PlaybackUrl>> {
        // 命中与使用时间的更新在同一事务；不让读后触碰把刚刷新的记录当作旧命中。
        self.cache_write_tx(move |tx| {
            if !same_generation(tx, &fingerprint)? { return Ok(None); }
            let value = tx.query_row("SELECT url,resolved_quality,instance_id,created_at,expires_at,last_used_at FROM playback_urls WHERE track_id=?1 AND quality=?2 AND (expires_at=0 OR expires_at>?3)", params![track_id,quality.as_str(),now], |row| {
                let raw: String = row.get(1)?;
                let resolved_quality: Quality = serde_json::from_value(serde_json::Value::String(raw)).map_err(|e| rusqlite::Error::FromSqlConversionFailure(1,rusqlite::types::Type::Text,Box::new(e)))?;
                Ok(PlaybackUrl { track_id: track_id.clone(), quality, url: row.get(0)?, resolved_quality, instance_id: row.get(2)?, created_at: row.get(3)?, expires_at: row.get(4)?, last_used_at: row.get(5)? })
            }).optional()?;
            if value.is_some() {
                tx.execute("UPDATE playback_urls SET last_used_at=?3 WHERE track_id=?1 AND quality=?2", params![track_id,quality.as_str(),now])?;
            }
            Ok(value)
        }).await
    }

    pub(crate) async fn put_playback_url(
        &self,
        fingerprint: String,
        value: PlaybackUrl,
        now: i64,
    ) -> Result<bool> {
        self.cache_write_tx(move |tx| {
            if !same_generation(tx, &fingerprint)? { return Ok(false); }
            tx.execute("DELETE FROM playback_urls WHERE expires_at<>0 AND expires_at<=?1", [now])?;
            tx.execute("INSERT INTO playback_urls(track_id,quality,url,resolved_quality,instance_id,created_at,expires_at,last_used_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT(track_id,quality) DO UPDATE SET url=excluded.url,resolved_quality=excluded.resolved_quality,instance_id=excluded.instance_id,created_at=excluded.created_at,expires_at=excluded.expires_at,last_used_at=excluded.last_used_at", params![value.track_id,value.quality.as_str(),value.url,value.resolved_quality.as_str(),value.instance_id,value.created_at,value.expires_at,value.last_used_at])?;
            tx.execute("DELETE FROM playback_urls WHERE (track_id,quality) IN (SELECT track_id,quality FROM playback_urls ORDER BY last_used_at DESC,created_at DESC,track_id,quality LIMIT -1 OFFSET 5000)", [])?;
            Ok(true)
        }).await
    }

    /// 只删除失败请求实际使用的版本，不能删掉另一个请求刚换出的新地址。
    pub(crate) async fn invalidate_playback_url(
        &self,
        fingerprint: String,
        value: PlaybackUrl,
    ) -> Result<()> {
        self.cache_write_tx(move |tx| {
            if same_generation(tx, &fingerprint)? {
                tx.execute(
                    "DELETE FROM playback_urls WHERE instance_id=?1 AND url=?2 AND created_at=?3",
                    params![value.instance_id, value.url, value.created_at],
                )?;
            }
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> PlaybackUrl {
        PlaybackUrl {
            track_id: "tr-wy-test".into(),
            quality: Quality::Flac,
            url: "https://media.invalid/a".into(),
            resolved_quality: Quality::K320,
            instance_id: "src-a".into(),
            created_at: 100,
            expires_at: 200,
            last_used_at: 100,
        }
    }

    #[tokio::test]
    async fn 直链有效期与配置指纹隔离且迟到作废不删除新版本() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Db::open(dir.path()).await?;
        db.reset_playback_urls("one".into()).await?;
        assert!(db.put_playback_url("one".into(), entry(), 100).await?);
        assert!(
            db.playback_url("one".into(), entry().track_id, Quality::Flac, 199)
                .await?
                .is_some()
        );
        assert!(
            db.playback_url("one".into(), entry().track_id, Quality::Flac, 200)
                .await?
                .is_none()
        );
        let mut next = entry();
        next.created_at = 150;
        next.url.push('b');
        db.put_playback_url("one".into(), next, 150).await?;
        db.invalidate_playback_url("one".into(), entry()).await?;
        assert!(
            db.playback_url("one".into(), entry().track_id, Quality::Flac, 160)
                .await?
                .is_some()
        );
        assert!(db.reset_playback_urls("two".into()).await?);
        assert!(!db.put_playback_url("one".into(), entry(), 100).await?);
        assert!(
            db.playback_url("two".into(), entry().track_id, Quality::Flac, 100)
                .await?
                .is_none()
        );
        assert!(!db.reset_playback_urls("two".into()).await?);
        Ok(())
    }
}
