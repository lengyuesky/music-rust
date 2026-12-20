//! 音源实例与调度持久化；fields 始终是已经加密的对象，不在数据库层解密。

use anyhow::{Result, ensure};
use lxsc_proto::{
    Settings, SourceRole,
    source::{InstanceCapability, InstanceMeta},
};
use rusqlite::{OptionalExtension, Row, params};
use serde::Serialize;

use super::Db;

// 不实现 Debug/Serialize，避免 payload 和密文通过通用日志或网页输出。
#[derive(Clone)]
pub(crate) struct SourceInstance {
    pub id: String,
    pub plugin_id: String,
    pub name: String,
    pub enabled: bool,
    pub payload: Option<Vec<u8>>,
    pub fields: Settings,
    pub fingerprint: String,
    pub meta: InstanceMeta,
    pub capabilities: Vec<InstanceCapability>,
    pub state: String,
    pub error: Option<String>,
    pub url: Option<String>,
    pub auto_update: bool,
    pub last_checked_at: Option<i64>,
    pub update_result: Option<String>,
    pub update_error: Option<String>,
    pub retry_at: Option<i64>,
    pub update_slot: i64,
    pub update_attempts: u32,
    /// 管理员覆盖的调度角色（其他平台）；None 跟随插件清单。不进入内容指纹，改动不重装、不清评分。
    pub role: Option<SourceRole>,
    /// 调度层级 1–9（其他平台），越小越先请求；同层 normal 并列竞速，fallback 按层级再按创建顺序。
    pub tier: u8,
    /// 是否参与其他平台（非 tx）调度；false 仅排除其他平台，不影响实例本身或 QQ 音乐。
    pub dispatch_enabled: bool,
    /// 是否参与 QQ 音乐（tx）调度；false 仅排除 QQ 音乐，不影响其他平台。
    pub tx_enabled: bool,
    /// 管理员覆盖的 QQ 音乐（tx）调度角色；None 跟随插件清单。
    pub tx_role: Option<SourceRole>,
    /// QQ 音乐（tx）调度层级 1–9。
    pub tx_tier: u8,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SourceDispatchSlot {
    pub enabled: bool,
    pub role: SourceRole,
    pub tier: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SourceDispatchView {
    pub default: SourceDispatchSlot,
    pub tx: SourceDispatchSlot,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SourceView {
    pub id: String,
    pub plugin_id: String,
    pub name: String,
    pub enabled: bool,
    pub payload_bytes: Option<usize>,
    pub fields: Settings,
    pub fingerprint: String,
    pub meta: InstanceMeta,
    pub capabilities: Vec<InstanceCapability>,
    pub state: String,
    pub error: Option<String>,
    pub url: Option<String>,
    pub auto_update: bool,
    pub last_checked_at: Option<i64>,
    pub update_result: Option<String>,
    pub update_error: Option<String>,
    pub retry_at: Option<i64>,
    pub next_check_at: Option<i64>,
    /// 生效角色（其他平台默认槽位）：管理员覆盖优先，否则为插件清单角色。
    pub role: SourceRole,
    pub tier: u8,
    /// 分区调度视图：default 用于除 tx 外所有平台，tx 专用于 QQ 音乐。
    pub dispatch: SourceDispatchView,
    pub created_at: i64,
    pub updated_at: i64,
}

const COLUMNS: &str = "id,plugin_id,name,enabled,payload,fields,fingerprint,meta,capabilities,state,error,url,auto_update,last_checked_at,update_result,update_error,retry_at,update_slot,update_attempts,created_at,updated_at,role,tier,dispatch_enabled,tx_enabled,tx_role,tx_tier";

fn role_text(role: Option<SourceRole>) -> Option<&'static str> {
    role.map(|role| match role {
        SourceRole::Normal => "normal",
        SourceRole::Fallback => "fallback",
    })
}

fn parse_role_column(row: &Row<'_>, index: usize) -> rusqlite::Result<Option<SourceRole>> {
    match row.get::<_, Option<String>>(index)?.as_deref() {
        None => Ok(None),
        Some("normal") => Ok(Some(SourceRole::Normal)),
        Some("fallback") => Ok(Some(SourceRole::Fallback)),
        Some(_) => Err(rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Text,
            "未知的音源调度角色".into(),
        )),
    }
}

fn instance_row(row: &Row<'_>) -> rusqlite::Result<SourceInstance> {
    fn json<T: serde::de::DeserializeOwned>(row: &Row<'_>, i: usize) -> rusqlite::Result<T> {
        let raw: String = row.get(i)?;
        serde_json::from_str(&raw).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(i, rusqlite::types::Type::Text, Box::new(e))
        })
    }
    Ok(SourceInstance {
        id: row.get(0)?,
        plugin_id: row.get(1)?,
        name: row.get(2)?,
        enabled: row.get(3)?,
        payload: row.get(4)?,
        fields: json(row, 5)?,
        fingerprint: row.get(6)?,
        meta: json(row, 7)?,
        capabilities: json(row, 8)?,
        state: row.get(9)?,
        error: row.get(10)?,
        url: row.get(11)?,
        auto_update: row.get(12)?,
        last_checked_at: row.get(13)?,
        update_result: row.get(14)?,
        update_error: row.get(15)?,
        retry_at: row.get(16)?,
        update_slot: row.get(17)?,
        update_attempts: row.get(18)?,
        created_at: row.get(19)?,
        updated_at: row.get(20)?,
        role: parse_role_column(row, 21)?,
        tier: row.get(22)?,
        dispatch_enabled: row.get(23)?,
        tx_enabled: row.get(24)?,
        tx_role: parse_role_column(row, 25)?,
        tx_tier: row.get(26)?,
    })
}

impl Db {
    pub(crate) async fn source_instances(&self) -> Result<Vec<SourceInstance>> {
        self.main_read_tx(|tx| {
            let mut statement = tx.prepare(&format!(
                "SELECT {COLUMNS} FROM source_instances ORDER BY created_at,id"
            ))?;
            Ok(statement
                .query_map([], instance_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
    }

    pub(crate) async fn source_instances_for_plugin(
        &self,
        plugin_id: &str,
    ) -> Result<Vec<SourceInstance>> {
        let plugin_id = plugin_id.to_owned();
        self.main_read_tx(move |tx| {
            let mut statement = tx.prepare(&format!(
                "SELECT {COLUMNS} FROM source_instances WHERE plugin_id=?1 ORDER BY created_at,id"
            ))?;
            Ok(statement
                .query_map([plugin_id], instance_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
    }

    pub(crate) async fn source_instance(&self, id: &str) -> Result<Option<SourceInstance>> {
        let id = id.to_owned();
        self.main_read_tx(move |tx| {
            Ok(tx
                .query_row(
                    &format!("SELECT {COLUMNS} FROM source_instances WHERE id=?1"),
                    [id],
                    instance_row,
                )
                .optional()?)
        })
        .await
    }

    /// 保存候选与旧指纹调度的作废在同一事务内；single 的唯一性也在写锁内检查。
    pub(crate) async fn save_source_instance(
        &self,
        value: SourceInstance,
        expected: Option<i64>,
        single: bool,
    ) -> Result<bool> {
        self.main_write_tx(move |tx| {
            let previous: Option<(i64, String)> = tx.query_row("SELECT updated_at,fingerprint FROM source_instances WHERE id=?1", [&value.id], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
            if previous.as_ref().map(|row| row.0) != expected { return Ok(false); }
            if single {
                let other: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM source_instances WHERE plugin_id=?1 AND id<>?2)", params![value.plugin_id,value.id], |row| row.get(0))?;
                if other { return Ok(false); }
            }
            tx.execute("INSERT INTO source_instances(id,plugin_id,name,enabled,payload,fields,fingerprint,meta,capabilities,state,error,url,auto_update,last_checked_at,update_result,update_error,retry_at,update_slot,update_attempts,created_at,updated_at,role,tier,dispatch_enabled,tx_enabled,tx_role,tx_tier)
                VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27)
                ON CONFLICT(id) DO UPDATE SET name=excluded.name,enabled=excluded.enabled,payload=excluded.payload,fields=excluded.fields,fingerprint=excluded.fingerprint,meta=excluded.meta,capabilities=excluded.capabilities,state=excluded.state,error=excluded.error,url=excluded.url,auto_update=excluded.auto_update,last_checked_at=excluded.last_checked_at,update_result=excluded.update_result,update_error=excluded.update_error,retry_at=excluded.retry_at,update_slot=excluded.update_slot,update_attempts=excluded.update_attempts,updated_at=excluded.updated_at,role=excluded.role,tier=excluded.tier,dispatch_enabled=excluded.dispatch_enabled,tx_enabled=excluded.tx_enabled,tx_role=excluded.tx_role,tx_tier=excluded.tx_tier",
                params![value.id,value.plugin_id,value.name,value.enabled,value.payload,serde_json::to_string(&value.fields)?,value.fingerprint,serde_json::to_string(&value.meta)?,serde_json::to_string(&value.capabilities)?,value.state,value.error,value.url,value.auto_update,value.last_checked_at,value.update_result,value.update_error,value.retry_at,value.update_slot,value.update_attempts,value.created_at,value.updated_at,role_text(value.role),value.tier,value.dispatch_enabled,value.tx_enabled,role_text(value.tx_role),value.tx_tier])?;
            if previous.is_some_and(|old| old.1 != value.fingerprint) {
                tx.execute("DELETE FROM source_schedules WHERE instance_id=?1", [&value.id])?;
            }
            Ok(true)
        }).await
    }

    pub(crate) async fn delete_source_instance(&self, id: &str) -> Result<bool> {
        let id = id.to_owned();
        self.main_write_tx(move |tx| {
            Ok(tx.execute("DELETE FROM source_instances WHERE id=?1", [id])? != 0)
        })
        .await
    }

    pub(crate) async fn source_schedules(&self) -> Result<Vec<(String, String)>> {
        self.main_read_tx(|tx| {
            let mut statement = tx.prepare("SELECT instance_id,payload FROM source_schedules")?;
            Ok(statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
    }

    /// 迟到的旧内容反馈不得覆盖新内容的调度状态。
    pub(crate) async fn save_source_schedule(
        &self,
        id: String,
        fingerprint: String,
        payload: String,
    ) -> Result<()> {
        ensure!(payload.len() <= 256 * 1024, "调度记录过大");
        self.main_write_tx(move |tx| {
            tx.execute("INSERT INTO source_schedules(instance_id,payload) SELECT id,?3 FROM source_instances WHERE id=?1 AND fingerprint=?2 ON CONFLICT(instance_id) DO UPDATE SET payload=excluded.payload", params![id,fingerprint,payload])?;
            Ok(())
        }).await
    }

    pub(crate) async fn delete_source_schedule(&self, id: &str) -> Result<()> {
        let id = id.to_owned();
        self.main_write_tx(move |tx| {
            tx.execute("DELETE FROM source_schedules WHERE instance_id=?1", [id])?;
            Ok(())
        })
        .await
    }
}
