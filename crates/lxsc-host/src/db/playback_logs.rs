//! 播放诊断事实，不写收听历史或 H5 的资料库/统计表。

use anyhow::Result;
use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use super::Db;

pub(crate) const LOG_RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1000;
pub(crate) const MAX_LOG_EVENTS: usize = 100;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlaybackLog {
    pub id: i64,
    pub user_id: Option<i64>,
    pub plugin_id: Option<String>,
    pub client: Option<String>,
    pub playback_key: String,
    pub track_id: String,
    pub resolved_track_id: Option<String>,
    pub instance_id: Option<String>,
    pub instance_name: Option<String>,
    pub requested_quality: Option<String>,
    pub quality: Option<String>,
    pub delivery: Option<String>,
    pub outcome: Option<String>,
    pub status: Option<String>,
    pub cached: bool,
    pub started_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlaybackEvent {
    #[serde(default)]
    pub id: i64,
    pub at: i64,
    pub stage: String,
    pub instance_id: Option<String>,
    pub platform: Option<String>,
    pub quality: Option<String>,
    pub status: Option<String>,
    pub cached: bool,
    pub error: Option<String>,
    pub elapsed_ms: Option<i64>,
}

/// 可选的全站诊断筛选；Web 原有用户归属查询仍使用相同的只读事务。
#[derive(Default)]
pub(crate) struct PlaybackLogFilter {
    pub outcome: Option<String>,
    pub track_id: Option<String>,
    pub instance_id: Option<String>,
    pub only_failed: bool,
}

const LOG_COLUMNS: &str = "id,user_id,plugin_id,client,playback_key,track_id,resolved_track_id,instance_id,instance_name,requested_quality,quality,delivery,outcome,status,cached,started_at,updated_at";
fn log_row(row: &Row<'_>) -> rusqlite::Result<PlaybackLog> {
    Ok(PlaybackLog {
        id: row.get(0)?,
        user_id: row.get(1)?,
        plugin_id: row.get(2)?,
        client: row.get(3)?,
        playback_key: row.get(4)?,
        track_id: row.get(5)?,
        resolved_track_id: row.get(6)?,
        instance_id: row.get(7)?,
        instance_name: row.get(8)?,
        requested_quality: row.get(9)?,
        quality: row.get(10)?,
        delivery: row.get(11)?,
        outcome: row.get(12)?,
        status: row.get(13)?,
        cached: row.get(14)?,
        started_at: row.get(15)?,
        updated_at: row.get(16)?,
    })
}

fn clean_logs(tx: &rusqlite::Transaction<'_>, now: i64) -> Result<()> {
    tx.execute(
        "DELETE FROM playback_logs WHERE started_at<?1",
        [now.saturating_sub(LOG_RETENTION_MS)],
    )?;
    Ok(())
}

impl Db {
    pub(crate) async fn begin_playback_log(&self, value: PlaybackLog) -> Result<i64> {
        self.main_write_tx(move |tx| {
            clean_logs(tx,value.started_at)?;
            tx.execute("INSERT INTO playback_logs(user_id,plugin_id,client,playback_key,track_id,requested_quality,outcome,started_at,updated_at) VALUES (?1,?2,?3,?4,?5,?6,'preparing',?7,?7)",params![value.user_id,value.plugin_id,value.client,value.playback_key,value.track_id,value.requested_quality,value.started_at])?;
            Ok(tx.last_insert_rowid())
        }).await
    }

    pub(crate) async fn update_playback_log(
        &self,
        value: PlaybackLog,
        events: Vec<PlaybackEvent>,
    ) -> Result<()> {
        self.main_write_tx(move |tx| {
            clean_logs(tx,value.updated_at)?;
            let exists = tx.execute("UPDATE playback_logs SET resolved_track_id=?2,instance_id=?3,instance_name=?4,quality=?5,delivery=?6,outcome=?7,status=?8,cached=?9,updated_at=?10 WHERE id=?1",params![value.id,value.resolved_track_id,value.instance_id,value.instance_name,value.quality,value.delivery,value.outcome,value.status,value.cached,value.updated_at])?;
            if exists != 0 { append_events(tx,value.id,events)?; }
            Ok(())
        }).await
    }

    pub(crate) async fn append_playback_events(
        &self,
        id: i64,
        events: Vec<PlaybackEvent>,
        now: i64,
    ) -> Result<()> {
        self.main_write_tx(move |tx| {
            clean_logs(tx, now)?;
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM playback_logs WHERE id=?1)",
                [id],
                |r| r.get(0),
            )?;
            if exists {
                append_events(tx, id, events)?;
            }
            Ok(())
        })
        .await
    }

    pub(crate) async fn cleanup_playback_logs(&self, now: i64) -> Result<()> {
        self.main_write_tx(move |tx| clean_logs(tx, now)).await
    }

    pub(crate) async fn playback_logs(
        &self,
        user: Option<i64>,
        limit: u32,
        offset: i64,
        now: i64,
    ) -> Result<(Vec<PlaybackLog>, u64)> {
        self.playback_logs_filtered(user, limit, offset, now, PlaybackLogFilter::default())
            .await
    }

    pub(crate) async fn playback_logs_filtered(
        &self,
        user: Option<i64>,
        limit: u32,
        offset: i64,
        now: i64,
        filter: PlaybackLogFilter,
    ) -> Result<(Vec<PlaybackLog>, u64)> {
        self.main_read_tx(move |tx| {
            let cutoff = now.saturating_sub(LOG_RETENTION_MS);
            // 筛选参数全部绑定，不拼接外来 SQL；数量与列表来自同一事务。
            let predicate = "(?1 IS NULL OR user_id=?1) AND started_at>=?2
                AND (?3 IS NULL OR outcome=?3)
                AND (?4 IS NULL OR track_id=?4 OR resolved_track_id=?4)
                AND (?5 IS NULL OR instance_id=?5 OR EXISTS (
                    SELECT 1 FROM playback_events e WHERE e.log_id=playback_logs.id AND e.instance_id=?5))
                AND (NOT ?6 OR outcome IN ('failed','interrupted'))";
            let total = tx.query_row(
                &format!("SELECT count(*) FROM playback_logs WHERE {predicate}"),
                params![user, cutoff, filter.outcome, filter.track_id, filter.instance_id, filter.only_failed],
                |row| row.get::<_, i64>(0),
            )?;
            let mut statement = tx.prepare(&format!(
                "SELECT {LOG_COLUMNS} FROM playback_logs WHERE {predicate} ORDER BY started_at DESC,id DESC LIMIT ?7 OFFSET ?8"
            ))?;
            let items = statement.query_map(
                params![user, cutoff, filter.outcome, filter.track_id, filter.instance_id, filter.only_failed, limit, offset],
                log_row,
            )?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok((items, u64::try_from(total)?))
        }).await
    }

    /// 在同一个只读事务里校验归属与取事件，避免鉴权和查询之间的状态变化。
    pub(crate) async fn playback_log_detail(
        &self,
        id: i64,
        user: Option<i64>,
        now: i64,
    ) -> Result<Option<(PlaybackLog, Vec<PlaybackEvent>)>> {
        self.main_read_tx(move |tx| {
            let log = tx.query_row(&format!("SELECT {LOG_COLUMNS} FROM playback_logs WHERE id=?1 AND (?2 IS NULL OR user_id=?2) AND started_at>=?3"),params![id,user,now.saturating_sub(LOG_RETENTION_MS)],log_row).optional()?;
            let Some(log) = log else { return Ok(None); };
            let mut statement = tx.prepare("SELECT id,at,stage,instance_id,platform,quality,status,cached,error,elapsed_ms FROM playback_events WHERE log_id=?1 ORDER BY at,id LIMIT 100")?;
            let events = statement.query_map([id], |row| Ok(PlaybackEvent {id:row.get(0)?,at:row.get(1)?,stage:row.get(2)?,instance_id:row.get(3)?,platform:row.get(4)?,quality:row.get(5)?,status:row.get(6)?,cached:row.get(7)?,error:row.get(8)?,elapsed_ms:row.get(9)?}))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(Some((log,events)))
        }).await
    }
}

fn append_events(
    tx: &rusqlite::Transaction<'_>,
    id: i64,
    events: Vec<PlaybackEvent>,
) -> Result<()> {
    // 保留最近 100 条，最终交付/中断事件不会被大量候选诊断挤掉。
    for event in events
        .into_iter()
        .rev()
        .take(MAX_LOG_EVENTS)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        tx.execute("INSERT INTO playback_events(log_id,at,stage,instance_id,platform,quality,status,cached,error,elapsed_ms) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",params![id,event.at,event.stage,event.instance_id,event.platform,event.quality,event.status,event.cached,event.error,event.elapsed_ms])?;
    }
    tx.execute("DELETE FROM playback_events WHERE log_id=?1 AND id NOT IN (SELECT id FROM playback_events WHERE log_id=?1 ORDER BY id DESC LIMIT 100)",[id])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secret::random_token;

    pub(crate) fn log(now: i64, user: i64) -> PlaybackLog {
        PlaybackLog {
            id: 0,
            user_id: Some(user),
            plugin_id: None,
            client: None,
            playback_key: random_token(16),
            track_id: "tr-wy-test".into(),
            resolved_track_id: None,
            instance_id: None,
            instance_name: None,
            requested_quality: Some("320k".into()),
            quality: None,
            delivery: None,
            outcome: None,
            status: None,
            cached: false,
            started_at: now,
            updated_at: now,
        }
    }

    #[tokio::test]
    async fn 日志只保留最近百条事件且三十天清理级联删除事件() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Db::open(dir.path()).await?;
        let id = db.begin_playback_log(log(1000, 1)).await?;
        db.append_playback_events(
            id,
            (0..150)
                .map(|n| PlaybackEvent {
                    at: 1000 + n,
                    stage: n.to_string(),
                    ..PlaybackEvent::default()
                })
                .collect(),
            1200,
        )
        .await?;
        let (_, events) = db.playback_log_detail(id, Some(1), 1200).await?.unwrap();
        assert_eq!(events.len(), 100);
        assert_eq!(events[0].stage, "50");
        assert!(db.playback_log_detail(id, Some(2), 1200).await?.is_none());
        assert_eq!(db.playback_logs(None, 50, 0, 1200).await?.1, 1);
        db.cleanup_playback_logs(1001 + LOG_RETENTION_MS).await?;
        assert_eq!(
            db.playback_logs(None, 50, 0, 1001 + LOG_RETENTION_MS)
                .await?
                .1,
            0
        );
        db.main_read_tx(|tx| {
            assert_eq!(
                tx.query_row("SELECT count(*) FROM playback_events", [], |r| r
                    .get::<_, i64>(0))?,
                0
            );
            Ok(())
        })
        .await?;
        Ok(())
    }
}
