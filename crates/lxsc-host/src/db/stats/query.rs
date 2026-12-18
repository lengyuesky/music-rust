//! 统计查询在一个只读快照中聚合；按日切范围，跨日会话在总计中只算一次。

use anyhow::Result;
use lxsc_proto::ArtistRef;
use rusqlite::{Row, Transaction, params};

use super::public_track;
use crate::{
    db::{Db, library::actor_in},
    stats::{
        ArtistRank, HistoryItem, ListeningDay, ListeningStats, PlatformRank, Scope, StatsError,
        Totals, TrackRank, Window, date,
    },
};

fn scope_in(tx: &Transaction<'_>, scope: Scope) -> Result<()> {
    let actor = actor_in(tx, scope.actor_id)?;
    if scope.user_id != Some(actor.id) && !actor.is_admin {
        return Err(StatsError::new(
            lxsc_proto::ErrorCode::Forbidden,
            "只有管理员可查看其他用户或全站统计",
        )
        .into());
    }
    if let Some(user_id) = scope.user_id {
        actor_in(tx, user_id)?;
    }
    Ok(())
}

const FROM: &str = " FROM listening_days d JOIN listening_sessions s ON s.id=d.session_id JOIN tracks t ON t.id=s.track_id WHERE d.day>=?1 AND d.day<=?2 AND (?3 IS NULL OR s.user_id=?3)";
const SUMS: &str = "coalesce(sum(CASE WHEN s.origin='web' THEN d.milliseconds ELSE 0 END),0),coalesce(sum(CASE WHEN s.origin='client' THEN d.milliseconds ELSE 0 END),0),count(DISTINCT s.id),count(DISTINCT CASE WHEN s.unknown_duration=1 THEN s.id END)";

fn number(row: &Row<'_>, index: usize) -> rusqlite::Result<u64> {
    let value: i64 = row.get(index)?;
    u64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(index, value))
}
fn totals(row: &Row<'_>, start: usize) -> rusqlite::Result<Totals> {
    let web_ms = number(row, start)?;
    let client_ms = number(row, start + 1)?;
    Ok(Totals {
        web_ms,
        client_ms,
        total_ms: web_ms + client_ms,
        plays: number(row, start + 2)?,
        unknown_duration: number(row, start + 3)?,
    })
}

impl Db {
    pub(crate) async fn stats_first_day(&self, scope: Scope) -> Result<Option<i64>> {
        self.main_read_tx(move |tx| {
            scope_in(tx, scope)?;
            Ok(tx.query_row("SELECT min(d.day) FROM listening_days d JOIN listening_sessions s ON s.id=d.session_id WHERE ?1 IS NULL OR s.user_id=?1", [scope.user_id], |row| row.get(0))?)
        }).await
    }
    pub(crate) async fn stats_summary(
        &self,
        scope: Scope,
        window: Window,
    ) -> Result<ListeningStats> {
        self.main_read_tx(move |tx| {
            scope_in(tx, scope)?;
            let args = params![window.from, window.to, scope.user_id];
            let (summary_totals, tracks) = tx.query_row(&format!("SELECT {SUMS},count(DISTINCT s.track_id){FROM}"), args, |row| Ok((totals(row, 0)?, number(row, 4)?)))?;
            let mut statement = tx.prepare(&format!("SELECT d.day,{SUMS}{FROM} GROUP BY d.day ORDER BY d.day"))?;
            let by_day = statement.query_map(args, |row| Ok((row.get::<_, i64>(0)?, totals(row, 1)?)))?.collect::<rusqlite::Result<std::collections::BTreeMap<_, _>>>()?;
            let active_days = by_day.len() as u64;
            let daily = (window.from..=window.to).map(|day| ListeningDay { day: date::label(day), totals: by_day.get(&day).cloned().unwrap_or_default() }).collect();
            let mut statement = tx.prepare(&format!("SELECT max(t.json),{SUMS}{FROM} GROUP BY s.track_id ORDER BY sum(d.milliseconds) DESC,count(DISTINCT s.id) DESC,s.track_id LIMIT 200"))?;
            let rows = statement.query_map(args, |row| Ok((row.get::<_, String>(0)?, totals(row, 1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            let top_tracks = rows.into_iter().map(|(json, totals)| Ok(TrackRank { track: public_track(json)?, totals })).collect::<Result<Vec<_>>>()?;
            // 与 Go 的主歌手口径一致，合作曲目不把总听歌时长重复分给每位歌手。
            let artist_key = "coalesce('id:'||json_extract(t.json,'$.artists[0].id'),'name:'||lower(trim(json_extract(t.json,'$.artists[0].name'))))";
            let mut statement = tx.prepare(&format!("SELECT t.platform,max(json_extract(t.json,'$.artists[0].id')),coalesce(max(json_extract(t.json,'$.artists[0].name')),'未知歌手'),{SUMS}{FROM} GROUP BY t.platform,{artist_key} ORDER BY sum(d.milliseconds) DESC,count(DISTINCT s.id) DESC,t.platform,{artist_key} LIMIT 200"))?;
            let top_artists = statement.query_map(args, |row| Ok(ArtistRank { artist: ArtistRef { platform: row.get(0)?, id: row.get(1)?, name: row.get(2)?, avatar: None, album_count: None }, totals: totals(row, 3)? }))?.collect::<rusqlite::Result<Vec<_>>>()?;
            let mut statement = tx.prepare(&format!("SELECT t.platform,{SUMS}{FROM} GROUP BY t.platform ORDER BY sum(d.milliseconds) DESC,t.platform"))?;
            let platforms = statement.query_map(args, |row| Ok(PlatformRank { platform: row.get(0)?, totals: totals(row, 1)? }))?.collect::<rusqlite::Result<Vec<_>>>()?;
            let mut statement = tx.prepare("SELECT h.id,h.played_at,t.json FROM history h JOIN tracks t ON t.id=h.track_id WHERE h.played_at>=?1 AND h.played_at<?2 AND (?3 IS NULL OR h.user_id=?3) ORDER BY h.played_at DESC,h.id DESC LIMIT 20")?;
            let rows = statement.query_map(params![date::day_start(window.from), date::day_start(window.to + 1), scope.user_id], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, String>(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            let recent = rows.into_iter().map(|(id, played_at, json)| Ok(HistoryItem { id, played_at, track: public_track(json)? })).collect::<Result<Vec<_>>>()?;
            let counted_days = (window.to - window.from + 1) as u64;
            Ok(ListeningStats { from: date::label(window.from), to: date::label(window.to), timezone: "Asia/Shanghai", tracks, active_days, counted_days, average_ms: summary_totals.total_ms / counted_days, totals: summary_totals, daily, top_tracks, top_artists, platforms, recent })
        }).await
    }
    pub(crate) async fn stats_history(
        &self,
        user_id: i64,
        limit: u32,
        offset: u64,
    ) -> Result<(Vec<HistoryItem>, u64)> {
        self.main_read_tx(move |tx| {
            actor_in(tx, user_id)?;
            let total = tx.query_row("SELECT count(*) FROM history WHERE user_id=?1", [user_id], |row| number(row, 0))?;
            let mut statement = tx.prepare("SELECT h.id,h.played_at,t.json FROM history h JOIN tracks t ON t.id=h.track_id WHERE h.user_id=?1 ORDER BY h.played_at DESC,h.id DESC LIMIT ?2 OFFSET ?3")?;
            let rows = statement.query_map(params![user_id, limit, offset as i64], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, String>(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            let items = rows.into_iter().map(|(id, played_at, json)| Ok(HistoryItem { id, played_at, track: public_track(json)? })).collect::<Result<Vec<_>>>()?;
            Ok((items, total))
        }).await
    }
}
