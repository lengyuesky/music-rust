//! 用户 API key 只存 SHA-256 摘要；列表和创建结果的元数据不包含摘要或凭据。

use anyhow::Result;
use lxsc_proto::host::User;
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use subtle::ConstantTimeEq;

use super::{Db, now_ms, users::read_user};

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ApiKeyView {
    pub(crate) id: i64,
    pub(crate) label: String,
    pub(crate) created_at: i64,
    pub(crate) expires_at: Option<i64>,
    pub(crate) last_used_at: Option<i64>,
}

fn read_key(row: &rusqlite::Row<'_>) -> rusqlite::Result<ApiKeyView> {
    Ok(ApiKeyView {
        id: row.get(0)?,
        label: row.get(1)?,
        created_at: row.get(2)?,
        expires_at: row.get(3)?,
        last_used_at: row.get(4)?,
    })
}

impl Db {
    /// 即使密钥过期也按其账户归属限频，不把原始 API key 保存在限频表中。
    pub(crate) async fn api_key_identity(&self, key_hash: String) -> Result<Option<String>> {
        self.main_read_tx(move |tx| {
            Ok(tx.query_row(
                "SELECT u.name FROM api_keys k JOIN users u ON u.id = k.user_id WHERE k.key_hash = ?1",
                [key_hash], |row| row.get(0),
            ).optional()?)
        }).await
    }

    /// 在同一个写事务中复核密钥有效性并更新使用时间，撤销/过期不能被读写间的竞态绕过。
    pub(crate) async fn consume_api_key(&self, key_hash: String, at: i64) -> Result<Option<User>> {
        self.main_write_tx(move |tx| {
            let row = tx.query_row(
                "SELECT u.id, u.name, u.is_admin, u.quality, u.created_at, u.credential_version,
                        k.id, k.key_hash, k.expires_at, k.last_used_at
                 FROM api_keys k JOIN users u ON u.id = k.user_id WHERE k.key_hash = ?1",
                [&key_hash], |row| Ok((read_user(row)?, row.get::<_, i64>(6)?, row.get::<_, String>(7)?, row.get::<_, Option<i64>>(8)?, row.get::<_, Option<i64>>(9)?)),
            ).optional()?;
            let Some((user, id, stored_hash, expires, last_used)) = row else { return Ok(None); };
            let matched = bool::from(stored_hash.as_bytes().ct_eq(key_hash.as_bytes()));
            if !matched || expires.is_some_and(|expires| expires <= at) { return Ok(None); }
            // 沿用 Go 的五分钟写入节流；每一次仍实时复核过期时间与是否已撤销。
            if last_used.is_none_or(|last| last < at.saturating_sub(300_000)) {
                tx.execute("UPDATE api_keys SET last_used_at = ?1 WHERE id = ?2", params![at, id])?;
            }
            Ok(Some(user))
        }).await
    }

    pub(crate) async fn create_api_key(
        &self,
        user_id: i64,
        key_hash: String,
        label: String,
        expires_at: Option<i64>,
    ) -> Result<ApiKeyView> {
        self.main_write_tx(move |tx| {
            let created_at = now_ms();
            tx.execute(
                "INSERT INTO api_keys(user_id, key_hash, label, created_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![user_id, key_hash, label, created_at, expires_at],
            )?;
            Ok(ApiKeyView { id: tx.last_insert_rowid(), label, created_at, expires_at, last_used_at: None })
        }).await
    }

    pub(crate) async fn api_keys_page(
        &self,
        user_id: i64,
        limit: u32,
        offset: i64,
    ) -> Result<(Vec<ApiKeyView>, u64)> {
        self.main_read_tx(move |tx| {
            let total: i64 = tx.query_row(
                "SELECT count(*) FROM api_keys WHERE user_id = ?1",
                [user_id],
                |row| row.get(0),
            )?;
            let mut statement = tx.prepare(
                "SELECT id, label, created_at, expires_at, last_used_at FROM api_keys
                 WHERE user_id = ?1 ORDER BY created_at DESC, id DESC LIMIT ?2 OFFSET ?3",
            )?;
            let keys = statement
                .query_map(params![user_id, limit, offset], read_key)?
                .collect::<rusqlite::Result<_>>()?;
            Ok((keys, u64::try_from(total)?))
        })
        .await
    }

    pub(crate) async fn delete_api_key(&self, user_id: i64, id: i64) -> Result<bool> {
        self.main_write_tx(move |tx| {
            Ok(tx.execute(
                "DELETE FROM api_keys WHERE user_id = ?1 AND id = ?2",
                params![user_id, id],
            )? != 0)
        })
        .await
    }
}
