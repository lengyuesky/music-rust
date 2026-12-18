//! 插件管理记录与卸载时的原子清理，不保存套接字、PID 等进程运行态。

use std::io;

use anyhow::Result;
use lxsc_proto::{PluginKind, Settings};
use rusqlite::{OptionalExtension, Row, params, types::Type};

use super::{Db, core::fault_key};

const PLUGIN_COLUMNS: &str = "id, kind, version, enabled, origin, origin_url, segment, root_mount, settings, installed_at, updated_at";

// 设置中可能含有密钥，不实现 Debug。
#[derive(Clone)]
pub struct PluginRecord {
    pub id: String,
    pub kind: PluginKind,
    pub version: String,
    pub enabled: bool,
    pub origin: String,
    pub origin_url: Option<String>,
    pub segment: Option<String>,
    pub root_mount: bool,
    pub settings: Settings,
    pub installed_at: i64,
    pub updated_at: i64,
}

impl Db {
    pub async fn plugin(&self, id: &str) -> Result<Option<PluginRecord>> {
        let id = id.to_owned();
        self.main_read(move |conn| {
            let mut statement = conn.prepare_cached(&format!(
                "SELECT {PLUGIN_COLUMNS} FROM plugins WHERE id = ?1"
            ))?;
            Ok(statement.query_row([id], plugin_from_row).optional()?)
        })
        .await
    }

    pub async fn plugins(&self) -> Result<Vec<PluginRecord>> {
        self.main_read(|conn| {
            let mut statement =
                conn.prepare_cached(&format!("SELECT {PLUGIN_COLUMNS} FROM plugins ORDER BY id"))?;
            Ok(statement
                .query_map([], plugin_from_row)?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    pub async fn upsert_plugin(&self, record: &PluginRecord) -> Result<()> {
        let record = record.clone();
        self.main_write(move |conn| {
            conn.execute(
                "INSERT INTO plugins(id, kind, version, enabled, origin, origin_url, segment,
                     root_mount, settings, installed_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(id) DO UPDATE SET kind = excluded.kind, version = excluded.version,
                     enabled = excluded.enabled, origin = excluded.origin, origin_url = excluded.origin_url,
                     segment = excluded.segment, root_mount = excluded.root_mount,
                     settings = excluded.settings, updated_at = excluded.updated_at",
                params![
                    record.id,
                    record.kind.as_str(),
                    record.version,
                    record.enabled,
                    record.origin,
                    record.origin_url,
                    record.segment,
                    record.root_mount,
                    serde_json::to_string(&record.settings)?,
                    record.installed_at,
                    record.updated_at,
                ],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn remove_plugin(&self, id: &str, clear_storage: bool) -> Result<bool> {
        let id = id.to_owned();
        self.main_write_tx(move |tx| {
            let removed = tx.execute("DELETE FROM plugins WHERE id = ?1", [&id])? > 0;
            tx.execute("DELETE FROM meta WHERE key = ?1", [fault_key(&id)])?;
            if clear_storage {
                tx.execute("DELETE FROM plugin_storage WHERE plugin_id = ?1", [&id])?;
            }
            Ok(removed)
        })
        .await
    }
}

fn plugin_from_row(row: &Row<'_>) -> rusqlite::Result<PluginRecord> {
    let kind: String = row.get(1)?;
    let kind = match kind.as_str() {
        "source" => PluginKind::Source,
        "platform" => PluginKind::Platform,
        "service" => PluginKind::Service,
        _ => {
            return Err(rusqlite::Error::FromSqlConversionFailure(
                1,
                Type::Text,
                Box::new(io::Error::new(io::ErrorKind::InvalidData, "无效的插件类型")),
            ));
        }
    };
    let settings: String = row.get(8)?;
    let settings = serde_json::from_str(&settings).map_err(|_| {
        rusqlite::Error::FromSqlConversionFailure(
            8,
            Type::Text,
            Box::new(io::Error::new(
                io::ErrorKind::InvalidData,
                "插件设置不是有效的 JSON 对象",
            )),
        )
    })?;
    Ok(PluginRecord {
        id: row.get(0)?,
        kind,
        version: row.get(2)?,
        enabled: row.get(3)?,
        origin: row.get(4)?,
        origin_url: row.get(5)?,
        segment: row.get(6)?,
        root_mount: row.get(7)?,
        settings,
        installed_at: row.get(9)?,
        updated_at: row.get(10)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lxsc_proto::host::{StorageGetRequest, StoragePutItem, StoragePutRequest};
    use serde_json::{Value, json};

    #[tokio::test]
    async fn plugin_settings_and_optional_storage_purge() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Db::open(dir.path()).await?;
        let mut record = PluginRecord {
            id: "test".into(),
            kind: PluginKind::Service,
            version: "1.0.0".into(),
            enabled: true,
            origin: "local".into(),
            origin_url: None,
            segment: Some("test".into()),
            root_mount: false,
            settings: Settings::new(),
            installed_at: 1,
            updated_at: 1,
        };
        db.upsert_plugin(&record).await?;
        record.enabled = false;
        record.version = "2.0.0".into();
        record.settings.insert("count".into(), json!(5));
        record.installed_at = 2;
        record.updated_at = 3;
        db.upsert_plugin(&record).await?;
        let saved = db.plugin("test").await?.unwrap();
        assert!(!saved.enabled);
        assert_eq!(saved.version, "2.0.0");
        assert_eq!(saved.installed_at, 1);
        assert_eq!(saved.updated_at, 3);
        assert_eq!(saved.settings, record.settings);
        assert_eq!(db.plugins().await?.len(), 1);
        db.storage_put(
            "test",
            StoragePutRequest {
                items: vec![StoragePutItem {
                    key: "sample".into(),
                    value: Value::Null,
                    ttl_ms: None,
                }],
            },
        )
        .await?;
        assert!(db.remove_plugin("test", false).await?);
        assert!(db.plugin("test").await?.is_none());
        drop(db);
        let db = Db::open(dir.path()).await?;
        let get_sample = || StorageGetRequest {
            keys: vec!["sample".into()],
        };
        assert_eq!(
            db.storage_get("test", get_sample())
                .await?
                .items
                .get("sample"),
            Some(&Value::Null)
        );
        db.upsert_plugin(&record).await?;
        assert!(db.remove_plugin("test", true).await?);
        assert!(db.storage_get("test", get_sample()).await?.items.is_empty());
        Ok(())
    }
}
