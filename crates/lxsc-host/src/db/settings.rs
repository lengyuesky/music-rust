//! 运行时设置的事务查询；键归属与 JSON 校验由设置服务负责。

use anyhow::Result;
use lxsc_proto::Settings;
use rusqlite::params;

use super::Db;

impl Db {
    pub(crate) async fn runtime_settings(&self) -> Result<Vec<(String, String)>> {
        self.main_read_tx(|tx| {
            let mut statement = tx.prepare("SELECT key, value FROM settings")?;
            Ok(statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    pub(crate) async fn save_runtime_settings(&self, patch: Settings) -> Result<()> {
        self.main_write_tx(move |tx| {
            let mut statement = tx.prepare(
                "INSERT INTO settings(key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            )?;
            for (key, value) in patch {
                statement.execute(params![key, serde_json::to_string(&value)?])?;
            }
            Ok(())
        })
        .await
    }
}
