//! 插件独立键值空间的校验、事务写入、过期过滤与字节序分页。

use anyhow::Result;
use lxsc_proto::{
    Settings,
    host::{
        STORAGE_KEY_MAX_BYTES, STORAGE_VALUE_MAX_BYTES, StorageDeleteRequest, StorageGetRequest,
        StorageGetResponse, StorageItem, StorageListRequest, StorageListResponse,
        StoragePutRequest, validate_storage_key,
    },
};
use rusqlite::{OptionalExtension, params};

use super::{Db, now_ms};

const STORAGE_PAGE_LIMIT: u32 = 256;

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("{0}")]
    BadRequest(&'static str),
    #[error("{0}")]
    LimitExceeded(&'static str),
    #[error("插件存储操作失败")]
    Internal(#[from] anyhow::Error),
}

impl Db {
    pub async fn storage_get(
        &self,
        plugin_id: &str,
        request: StorageGetRequest,
    ) -> Result<StorageGetResponse, StorageError> {
        validate_keys(&request.keys)?;
        let plugin_id = plugin_id.to_owned();
        Ok(self
            .main_read_tx(move |tx| {
                let now = now_ms();
                let mut items = Settings::new();
                {
                    let mut statement = tx.prepare_cached(
                        "SELECT value FROM plugin_storage WHERE plugin_id = ?1 AND key = ?2
                         AND (expires_at IS NULL OR expires_at > ?3)",
                    )?;
                    for key in request.keys {
                        let value = statement
                            .query_row(params![plugin_id, key.as_bytes(), now], |row| {
                                row.get::<_, String>(0)
                            })
                            .optional()?;
                        if let Some(value) = value {
                            items.insert(key, serde_json::from_str(&value)?);
                        }
                    }
                }
                Ok(StorageGetResponse { items })
            })
            .await?)
    }

    pub async fn storage_put(
        &self,
        plugin_id: &str,
        request: StoragePutRequest,
    ) -> Result<(), StorageError> {
        let mut rows = Vec::with_capacity(request.items.len());
        for item in request.items {
            validate_key(&item.key)?;
            let value = serde_json::to_string(&item.value).map_err(anyhow::Error::from)?;
            if value.len() > STORAGE_VALUE_MAX_BYTES {
                return Err(StorageError::LimitExceeded("单个存储值不得超过 64 KiB"));
            }
            rows.push((item.key, value, item.ttl_ms));
        }
        if rows.is_empty() {
            return Ok(());
        }
        let plugin_id = plugin_id.to_owned();
        Ok(self
            .main_write_tx(move |tx| {
                let now = now_ms();
                {
                    let mut statement = tx.prepare_cached(
                        "INSERT INTO plugin_storage(plugin_id, key, value, expires_at)
                         VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT(plugin_id, key) DO UPDATE SET value = excluded.value, expires_at = excluded.expires_at",
                    )?;
                    for (key, value, ttl) in rows {
                        let expires_at = ttl.map(|ttl| now.saturating_add_unsigned(ttl));
                        statement.execute(params![plugin_id, key.as_bytes(), value, expires_at])?;
                    }
                }
                tx.execute(
                    "DELETE FROM plugin_storage WHERE plugin_id = ?1 AND expires_at <= ?2",
                    params![plugin_id, now],
                )?;
                Ok(())
            })
            .await?)
    }

    pub async fn storage_delete(
        &self,
        plugin_id: &str,
        request: StorageDeleteRequest,
    ) -> Result<(), StorageError> {
        validate_keys(&request.keys)?;
        if request.keys.is_empty() {
            return Ok(());
        }
        let plugin_id = plugin_id.to_owned();
        Ok(self
            .main_write_tx(move |tx| {
                {
                    let mut statement = tx.prepare_cached(
                        "DELETE FROM plugin_storage WHERE plugin_id = ?1 AND key = ?2",
                    )?;
                    for key in request.keys {
                        statement.execute(params![plugin_id, key.as_bytes()])?;
                    }
                }
                Ok(())
            })
            .await?)
    }

    pub async fn storage_list(
        &self,
        plugin_id: &str,
        request: StorageListRequest,
    ) -> Result<StorageListResponse, StorageError> {
        if request.limit == 0 {
            return Err(StorageError::BadRequest("存储分页的 limit 必须大于零"));
        }
        // limit 是上限；为响应大小再设一层上限，调用方可继续翻页。
        let limit = request.limit.min(STORAGE_PAGE_LIMIT) as usize;
        let prefix = request.prefix.into_bytes();
        let mut lower = prefix.clone();
        if let Some(cursor) = request.cursor {
            let cursor_error = StorageError::BadRequest("无效的存储分页游标");
            if cursor.is_empty() || cursor.len() > STORAGE_KEY_MAX_BYTES * 2 {
                return Err(cursor_error);
            }
            let cursor =
                hex::decode(cursor).map_err(|_| StorageError::BadRequest("无效的存储分页游标"))?;
            if !cursor.starts_with(&prefix) || std::str::from_utf8(&cursor).is_err() {
                return Err(cursor_error);
            }
            lower = cursor;
            // 在字节序中 key > cursor 等价于 key >= cursor + 0x00。
            lower.push(0);
        }
        let upper = prefix_upper_bound(prefix);
        let plugin_id = plugin_id.to_owned();
        Ok(self
            .main_read(move |conn| {
                // 用主键的字节范围匹配前缀，`%`、`_` 和 NUL 都按字面值处理。
                let sql = if upper.is_some() {
                    "SELECT key, value FROM plugin_storage WHERE plugin_id = ?1 AND key >= ?2
                     AND key < ?3 AND (expires_at IS NULL OR expires_at > ?4) ORDER BY key LIMIT ?5"
                } else {
                    "SELECT key, value FROM plugin_storage WHERE plugin_id = ?1 AND key >= ?2
                     AND (expires_at IS NULL OR expires_at > ?4) ORDER BY key LIMIT ?5"
                };
                let mut statement = conn.prepare_cached(sql)?;
                let mut rows = statement.query(params![
                    plugin_id,
                    lower,
                    upper,
                    now_ms(),
                    (limit + 1) as i64
                ])?;
                let mut items = Vec::new();
                let mut has_more = false;
                while let Some(row) = rows.next()? {
                    if items.len() == limit {
                        has_more = true;
                        break;
                    }
                    let key = std::str::from_utf8(row.get_ref(0)?.as_blob()?)?.to_owned();
                    let value = serde_json::from_str(row.get_ref(1)?.as_str()?)?;
                    items.push(StorageItem { key, value });
                }
                let next_cursor = if has_more {
                    items.last().map(|item| hex::encode(item.key.as_bytes()))
                } else {
                    None
                };
                Ok(StorageListResponse { items, next_cursor })
            })
            .await?)
    }
}

fn validate_keys(keys: &[String]) -> Result<(), StorageError> {
    for key in keys {
        validate_key(key)?;
    }
    Ok(())
}

fn validate_key(key: &str) -> Result<(), StorageError> {
    if !validate_storage_key(key) {
        return Err(StorageError::BadRequest("存储键长度必须为 1–256 字节"));
    }
    Ok(())
}

fn prefix_upper_bound(mut prefix: Vec<u8>) -> Option<Vec<u8>> {
    while let Some(byte) = prefix.pop() {
        if let Some(next) = byte.checked_add(1) {
            prefix.push(next);
            return Some(prefix);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use lxsc_proto::host::StoragePutItem;
    use serde_json::{Value, json};

    #[tokio::test]
    async fn storage_enforces_bounds_and_batch_atomicity() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Db::open(dir.path()).await?;
        let key = "界".repeat(85) + "x";
        let max_value = json!("x".repeat(STORAGE_VALUE_MAX_BYTES - 2));
        db.storage_put("alpha", put([item(&key, max_value.clone(), None)]))
            .await?;
        assert_eq!(
            db.storage_get("alpha", get([&key])).await?.items.get(&key),
            Some(&max_value)
        );
        assert!(matches!(
            db.storage_put(
                "alpha",
                put([
                    item(&key, json!(42), None),
                    item(
                        "too-big",
                        json!("x".repeat(STORAGE_VALUE_MAX_BYTES - 1)),
                        None
                    ),
                ])
            )
            .await,
            Err(StorageError::LimitExceeded(_))
        ));
        assert!(matches!(
            db.storage_put("alpha", put([item("", json!(0), None)]))
                .await,
            Err(StorageError::BadRequest(_))
        ));
        assert!(matches!(
            db.storage_get("alpha", get([&"界".repeat(86)])).await,
            Err(StorageError::BadRequest(_))
        ));
        assert_eq!(
            db.storage_get("alpha", get([&key])).await?.items.get(&key),
            Some(&max_value)
        );

        db.main_write(|conn| {
            conn.execute_batch(
                "CREATE TEMP TRIGGER fail_storage_test BEFORE INSERT ON plugin_storage
                 WHEN NEW.key = X'626C6F636B6564' BEGIN
                    SELECT RAISE(ABORT, 'test rejection');
                 END",
            )?;
            Ok(())
        })
        .await?;
        assert!(matches!(
            db.storage_put(
                "alpha",
                put([
                    item("uncommitted", json!(1), None),
                    item("blocked", json!(2), None),
                ])
            )
            .await,
            Err(StorageError::Internal(_))
        ));
        assert!(
            db.storage_get("alpha", get(["uncommitted", "blocked"]))
                .await?
                .items
                .is_empty()
        );
        Ok(())
    }

    #[tokio::test]
    async fn storage_namespace_ttl_and_cursor_are_enforced() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Db::open(dir.path()).await?;
        db.storage_put(
            "alpha",
            put([
                item("p%", json!(0), None),
                item("p%\0", json!(1), None),
                item("p%_", json!(2), None),
                item("p%é", json!(3), Some(60_000)),
                item("p%汉", json!(4), Some(0)),
                item("p_a", json!(5), None),
                item("p%z", json!(6), Some(60_000)),
            ]),
        )
        .await?;
        db.storage_put("bravo", put([item("p%_", json!("elsewhere"), None)]))
            .await?;
        db.main_write(|conn| {
            conn.execute(
                "UPDATE plugin_storage SET expires_at = 0 WHERE plugin_id = ?1 AND key = ?2",
                params!["alpha", "p%z".as_bytes()],
            )?;
            Ok(())
        })
        .await?;
        let gotten = db
            .storage_get("alpha", get(["p%_", "p%z", "p%汉", "absent"]))
            .await?;
        assert_eq!(gotten.items.len(), 1);
        assert_eq!(gotten.items.get("p%_"), Some(&json!(2)));
        assert_eq!(
            db.storage_get("bravo", get(["p%_"]))
                .await?
                .items
                .get("p%_"),
            Some(&json!("elsewhere"))
        );
        let first = db.storage_list("alpha", list("p%", 1, None)).await?;
        assert_eq!(list_keys(&first), ["p%"]);
        assert!(first.next_cursor.is_some());
        // 前页最后一项被删除后，游标仍按字节排序继续，下一项可以包含 NUL。
        db.storage_delete(
            "alpha",
            StorageDeleteRequest {
                keys: vec!["p%".into()],
            },
        )
        .await?;
        let second = db
            .storage_list("alpha", list("p%", 2, first.next_cursor))
            .await?;
        assert_eq!(list_keys(&second), ["p%\0", "p%_"]);
        assert!(second.next_cursor.is_some());
        let third = db
            .storage_list("alpha", list("p%", 2, second.next_cursor.clone()))
            .await?;
        assert_eq!(list_keys(&third), ["p%é"]);
        assert!(third.next_cursor.is_none());
        assert_eq!(
            list_keys(&db.storage_list("alpha", list("p_", 5, None)).await?),
            ["p_a"]
        );
        assert_eq!(
            list_keys(&db.storage_list("alpha", list("", 8, None)).await?),
            ["p%\0", "p%_", "p%é", "p_a"]
        );
        assert!(matches!(
            db.storage_list("alpha", list("p_", 1, second.next_cursor))
                .await,
            Err(StorageError::BadRequest(_))
        ));
        assert!(matches!(
            db.storage_list("alpha", list("p_", 0, None)).await,
            Err(StorageError::BadRequest(_))
        ));
        Ok(())
    }

    fn put(items: impl IntoIterator<Item = StoragePutItem>) -> StoragePutRequest {
        StoragePutRequest {
            items: items.into_iter().collect(),
        }
    }

    fn get<const N: usize>(keys: [&str; N]) -> StorageGetRequest {
        StorageGetRequest {
            keys: keys.into_iter().map(str::to_owned).collect(),
        }
    }

    fn item(key: &str, value: Value, ttl_ms: Option<u64>) -> StoragePutItem {
        StoragePutItem {
            key: key.into(),
            value,
            ttl_ms,
        }
    }

    fn list(prefix: &str, limit: u32, cursor: Option<String>) -> StorageListRequest {
        StorageListRequest {
            prefix: prefix.into(),
            limit,
            cursor,
        }
    }

    fn list_keys(response: &StorageListResponse) -> Vec<&str> {
        response
            .items
            .iter()
            .map(|item| item.key.as_str())
            .collect()
    }
}
