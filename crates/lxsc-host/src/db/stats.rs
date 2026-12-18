//! 播放上报与网页进度的事务持久化；防重、历史和每日统计不分开提交。

mod query;

use anyhow::Result;
use lxsc_proto::{
    Track,
    host::{NowPlayingItem, PlaybackEvent},
};
use rusqlite::{OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};

use super::{Db, PreparedTracks, library::actor_in};
use crate::{
    secret::random_token,
    stats::{Origin, ProgressWrite, ReportWrite, StatsError, date},
};

const NOW_PLAYING_MS: i64 = 600_000;
const DUPLICATE_MS: i64 = 5000;
const WEB_TIME_PREFIX: &str = "web-time:";

// 网页不使用客户端的短窗防重键，复用此列保存原始起点身份，无需变更表结构。
fn web_time_key(started_at: i64) -> String {
    format!("{WEB_TIME_PREFIX}{started_at}")
}

fn same_web_start(
    stored_started_at: i64,
    normalized_started_at: i64,
    stored_key: Option<&str>,
    submitted_started_at: i64,
) -> bool {
    match stored_key.filter(|key| key.starts_with(WEB_TIME_PREFIX)) {
        Some(key) => key == web_time_key(submitted_started_at),
        // 旧数据没有原始起点标记，继续执行原有的严格起点约束。
        None => stored_started_at == normalized_started_at,
    }
}

fn now_playing_in(
    tx: &Transaction<'_>,
    user_id: i64,
    client: &str,
    track_id: &str,
    at: i64,
) -> Result<()> {
    tx.execute(
        "DELETE FROM now_playing WHERE updated_at<=?1",
        [at - NOW_PLAYING_MS],
    )?;
    tx.execute("INSERT INTO now_playing(user_id,client,track_id,updated_at) VALUES(?1,?2,?3,?4) ON CONFLICT(user_id,client) DO UPDATE SET track_id=excluded.track_id,updated_at=excluded.updated_at", params![user_id, client, track_id, at])?;
    tx.execute("DELETE FROM now_playing WHERE user_id=?1 AND client NOT IN(SELECT client FROM now_playing WHERE user_id=?1 ORDER BY updated_at DESC,client LIMIT 20)", [user_id])?;
    Ok(())
}

fn history_in(
    tx: &Transaction<'_>,
    user_id: i64,
    track_id: &str,
    at: i64,
    session_id: i64,
) -> Result<()> {
    tx.execute(
        "INSERT INTO history(user_id,track_id,played_at) VALUES(?1,?2,?3)",
        params![user_id, track_id, at],
    )?;
    tx.execute(
        "UPDATE listening_sessions SET history_recorded=1 WHERE id=?1",
        [session_id],
    )?;
    Ok(())
}

fn days_in(tx: &Transaction<'_>, session_id: i64, days: &[(i64, u64)]) -> Result<()> {
    for (day, milliseconds) in days {
        tx.execute("INSERT INTO listening_days(session_id,day,milliseconds) VALUES(?1,?2,?3) ON CONFLICT(session_id,day) DO UPDATE SET milliseconds=max(listening_days.milliseconds,excluded.milliseconds)", params![session_id, day, i64::try_from(*milliseconds)?])?;
    }
    Ok(())
}

impl Db {
    pub(crate) async fn stats_report(
        &self,
        write: ReportWrite,
        prepared: PreparedTracks,
    ) -> Result<()> {
        self.main_write_tx(move |tx| {
            let input = write.request;
            actor_in(tx, input.user_id)?;
            prepared.persist_in(tx)?;
            if input.event == PlaybackEvent::Started {
                return now_playing_in(tx, input.user_id, &input.client, &input.track_id, write.at);
            }
            let played_at = input.played_at.unwrap_or(write.at);
            let report_key = input.session_key.as_ref().map(|key| match write.origin {
                Origin::Web => web_time_key(write.submitted_played_at),
                Origin::Client => {
                    let json = serde_json::to_vec(&(&input.client, key, &input.track_id)).expect("会话身份总能序列化");
                    hex::encode(Sha256::digest(json))
                }
            });
            if matches!(write.origin, Origin::Client) && let Some(key) = &report_key {
                let duplicate: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM listening_sessions WHERE user_id=?1 AND origin=?2 AND report_key=?3 AND reported_at>?4 AND reported_at<=?5 AND abs(started_at-?6)<?7)",
                    params![input.user_id, write.origin.as_str(), key, write.at - DUPLICATE_MS, write.at, played_at, DUPLICATE_MS], |row| row.get(0))?;
                if duplicate { return Ok(()); }
            }
            let session_key = match (write.origin, &input.session_key) {
                (Origin::Web, Some(key)) => format!("web:{key}"),
                _ => format!("played:{}", random_token(24)),
            };
            tx.execute("INSERT INTO listening_sessions(user_id,origin,session_key,track_id,started_at,unknown_duration,report_key,reported_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT(user_id,origin,session_key) DO NOTHING",
                params![input.user_id, write.origin.as_str(), session_key, input.track_id, played_at, write.duration_ms == 0, report_key, write.at])?;
            let (id, track_id, started_at, recorded, stored_key): (i64, String, i64, bool, Option<String>) = tx.query_row("SELECT id,track_id,started_at,history_recorded,report_key FROM listening_sessions WHERE user_id=?1 AND origin=?2 AND session_key=?3", params![input.user_id, write.origin.as_str(), session_key], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)))?;
            if track_id != input.track_id || (matches!(write.origin, Origin::Web) && !same_web_start(started_at, played_at, stored_key.as_deref(), write.submitted_played_at)) { return Err(StatsError::bad_request("同一网页播放会话不能更换曲目或起点").into()); }
            // 网页进度和 played 共用同一会话，已经计数的会话不再按整曲兜底重复估算。
            if recorded { return Ok(()); }
            days_in(tx, id, &date::split(started_at, write.duration_ms))?;
            tx.execute("UPDATE listening_sessions SET unknown_duration=?2,reported_at=?3 WHERE id=?1", params![id, write.duration_ms == 0, write.at])?;
            history_in(tx, input.user_id, &input.track_id, started_at, id)
        }).await
    }
    pub(crate) async fn stats_web_started_at(
        &self,
        user_id: i64,
        session_key: &str,
        submitted_started_at: i64,
    ) -> Result<Option<i64>> {
        let key = format!("web:{session_key}");
        let identity = web_time_key(submitted_started_at);
        self.main_read(move |connection| {
            Ok(connection
                .query_row(
                    "SELECT started_at FROM listening_sessions WHERE user_id=?1 AND origin='web' AND session_key=?2 AND report_key=?3",
                    params![user_id, key, identity],
                    |row| row.get(0),
                )
                .optional()?)
        })
        .await
    }

    pub(crate) async fn stats_progress(
        &self,
        write: ProgressWrite,
        prepared: PreparedTracks,
    ) -> Result<()> {
        self.main_write_tx(move |tx| {
            actor_in(tx, write.user_id)?;
            prepared.persist_in(tx)?;
            let key = format!("web:{}", write.session_key);
            tx.execute("INSERT INTO listening_sessions(user_id,origin,session_key,track_id,started_at,unknown_duration,reported_at,report_key) VALUES(?1,'web',?2,?3,?4,0,?5,?6) ON CONFLICT(user_id,origin,session_key) DO NOTHING", params![write.user_id, key, write.track_id, write.started_at, write.at, web_time_key(write.submitted_started_at)])?;
            let (id, track_id, started_at, recorded, stored_key): (i64, String, i64, bool, Option<String>) = tx.query_row("SELECT id,track_id,started_at,history_recorded,report_key FROM listening_sessions WHERE user_id=?1 AND origin='web' AND session_key=?2", params![write.user_id, key], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)))?;
            if track_id != write.track_id || !same_web_start(started_at, write.started_at, stored_key.as_deref(), write.submitted_started_at) { return Err(StatsError::bad_request("听歌进度与原网页会话不一致").into()); }
            let positive = write.days.into_iter().filter(|(_, milliseconds)| *milliseconds > 0).collect::<Vec<_>>();
            if !positive.is_empty() {
                days_in(tx, id, &positive)?;
                tx.execute("UPDATE listening_sessions SET unknown_duration=0,reported_at=max(reported_at,?2) WHERE id=?1", params![id, write.at])?;
                if !recorded { history_in(tx, write.user_id, &write.track_id, started_at, id)?; }
            }
            Ok(())
        }).await
    }
    pub(crate) async fn stats_now_playing(&self, at: i64) -> Result<Vec<NowPlayingItem>> {
        self.main_read_tx(move |tx| {
            let mut statement = tx.prepare("SELECT u.name,n.track_id,n.client,n.updated_at FROM now_playing n JOIN users u ON u.id=n.user_id WHERE n.updated_at>?1 AND n.updated_at<=?2 ORDER BY n.updated_at DESC,u.id,n.client")?;
            Ok(statement.query_map(params![at - NOW_PLAYING_MS, at], |row| Ok(NowPlayingItem { user_name: row.get(0)?, track_id: row.get(1)?, client: row.get(2)?, updated_at: row.get(3)? }))?.collect::<rusqlite::Result<_>>()?)
        }).await
    }
    pub(crate) async fn stats_history_ids(
        &self,
        user_id: i64,
        limit: u32,
        frequent: bool,
    ) -> Result<Vec<String>> {
        self.main_read_tx(move |tx| {
            actor_in(tx, user_id)?;
            let order = if frequent { "count(*) DESC,max(played_at) DESC,track_id" } else { "max(played_at) DESC,max(id) DESC,track_id" };
            let mut statement = tx.prepare(&format!("SELECT track_id FROM history WHERE user_id=?1 GROUP BY track_id ORDER BY {order} LIMIT ?2"))?;
            Ok(statement.query_map(params![user_id, limit], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?)
        }).await
    }
}

pub(super) fn public_track(json: String) -> Result<Track> {
    Ok(serde_json::from_str::<Track>(&json)?.without_extra())
}
