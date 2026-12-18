//! 订阅的配置版本、原子增量应用与持久化退避。

use anyhow::Result;
use rusqlite::{OptionalExtension, Transaction, params};

use super::{actor_in, playlist_in, replace_ids_in};
use crate::{
    db::{Db, PreparedTracks, now_ms},
    library::{LibraryError, Subscription, SubscriptionUpdate, SyncResult},
    secret::random_token,
};

const INTERVAL_MS: i64 = 86_400_000;
const RETRY_MS: i64 = 3_600_000;

fn subscription_in(tx: &Transaction<'_>, id: &str) -> Result<Option<Subscription>> {
    let row = tx.query_row("SELECT platform,remote_id,auto,version,seen,next_at,last_at,error,failures FROM playlist_subscriptions WHERE playlist_id=?1", [id], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, bool>(2)?, row.get::<_, String>(3)?, row.get::<_, String>(4)?, row.get::<_, Option<i64>>(5)?, row.get::<_, Option<i64>>(6)?, row.get::<_, Option<String>>(7)?, row.get::<_, u32>(8)?))
    }).optional()?;
    row.map(
        |(platform, remote_id, auto, version, seen, next_at, last_at, error, failures)| {
            Ok(Subscription {
                playlist_id: id.into(),
                platform,
                remote_id,
                auto,
                version,
                seen: serde_json::from_str(&seen)?,
                next_at,
                last_at,
                error,
                failures,
            })
        },
    )
    .transpose()
}

impl Db {
    pub(crate) async fn library_subscription(
        &self,
        user_id: i64,
        id: String,
    ) -> Result<Option<Subscription>> {
        self.main_read_tx(move |tx| {
            playlist_in(tx, &id, &actor_in(tx, user_id)?, true, false)?;
            subscription_in(tx, &id)
        })
        .await
    }
    pub(crate) async fn library_subscription_snapshot(
        &self,
        user_id: i64,
        id: String,
    ) -> Result<(lxsc_proto::host::Playlist, Subscription)> {
        self.main_read_tx(move |tx| {
            let playlist = playlist_in(tx, &id, &actor_in(tx, user_id)?, true, true)?;
            let subscription = subscription_in(tx, &id)?
                .ok_or_else(|| LibraryError::not_found("歌单尚未配置订阅"))?;
            Ok((playlist, subscription))
        })
        .await
    }
    pub(crate) async fn library_put_subscription(
        &self,
        user_id: i64,
        id: String,
        source: Option<(String, String)>,
        auto: bool,
    ) -> Result<Option<Subscription>> {
        self.main_write_tx(move |tx| {
            playlist_in(tx, &id, &actor_in(tx, user_id)?, true, false)?;
            if let Some((platform, remote_id)) = source {
                tx.execute("INSERT INTO playlist_subscriptions(playlist_id,platform,remote_id,auto,version,seen,next_at,failures) VALUES(?1,?2,?3,?4,?5,'[]',?6,0)
                    ON CONFLICT(playlist_id) DO UPDATE SET seen=CASE WHEN playlist_subscriptions.platform=excluded.platform AND playlist_subscriptions.remote_id=excluded.remote_id THEN playlist_subscriptions.seen ELSE '[]' END,
                    last_at=CASE WHEN playlist_subscriptions.platform=excluded.platform AND playlist_subscriptions.remote_id=excluded.remote_id THEN playlist_subscriptions.last_at ELSE NULL END,
                    platform=excluded.platform,remote_id=excluded.remote_id,auto=excluded.auto,version=excluded.version,next_at=excluded.next_at,error=NULL,failures=0",
                    params![id, platform, remote_id, auto, random_token(16), auto.then(|| now_ms() + INTERVAL_MS)])?;
            } else { tx.execute("DELETE FROM playlist_subscriptions WHERE playlist_id=?1", [&id])?; }
            subscription_in(tx, &id)
        }).await
    }
    pub(crate) async fn library_apply_subscription(
        &self,
        update: SubscriptionUpdate,
        prepared: PreparedTracks,
    ) -> Result<SyncResult> {
        self.main_write_tx(move |tx| {
            let actor = actor_in(tx, update.user_id)?;
            let current = playlist_in(tx, &update.playlist_id, &actor, true, true)?;
            let subscription = subscription_in(tx, &update.playlist_id)?.ok_or_else(LibraryError::conflict)?;
            if current.revision != update.expected || subscription.version != update.subscription.version { return Err(LibraryError::conflict().into()); }
            prepared.persist_in(tx)?;
            replace_ids_in(tx, &current, &update.ids)?;
            let at = now_ms();
            tx.execute("UPDATE playlist_subscriptions SET seen=?2,next_at=?3,last_at=?4,error=NULL,failures=0,version=?5 WHERE playlist_id=?1",
                params![update.playlist_id, serde_json::to_string(&update.seen)?, subscription.auto.then_some(at + INTERVAL_MS), at, random_token(16)])?;
            Ok(SyncResult { playlist: playlist_in(tx, &update.playlist_id, &actor, true, false)?, subscription: subscription_in(tx, &update.playlist_id)?.expect("事务内订阅存在"), added: update.added })
        }).await
    }
    pub(crate) async fn library_due_subscriptions(&self, at: i64) -> Result<Vec<(i64, String)>> {
        self.main_read_tx(move |tx| {
            let mut statement = tx.prepare("SELECT p.user_id,s.playlist_id FROM playlist_subscriptions s JOIN playlists p ON p.id=s.playlist_id WHERE s.auto=1 AND s.next_at<=?1 ORDER BY s.next_at,s.playlist_id LIMIT 10")?;
            Ok(statement.query_map([at], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<rusqlite::Result<_>>()?)
        }).await
    }
    pub(crate) async fn library_subscription_failed(
        &self,
        subscription: Subscription,
        code: String,
    ) -> Result<()> {
        self.main_write_tx(move |tx| {
            let failures = subscription.failures.saturating_add(1).min(32);
            let delay = RETRY_MS.saturating_mul(1i64 << failures.saturating_sub(1).min(5)).min(INTERVAL_MS);
            // 不回显平台消息，只保存稳定错误码和通用提示；迟到失败不能覆盖新配置/成功。
            let error = format!("同步失败（{code}），本地歌单未变更，将按退避时间重试");
            tx.execute("UPDATE playlist_subscriptions SET next_at=?3,error=?4,failures=?5,version=?6 WHERE playlist_id=?1 AND version=?2",
                params![subscription.playlist_id, subscription.version, subscription.auto.then(|| now_ms() + delay), error, failures, random_token(16)])?;
            Ok(())
        }).await
    }
}
