//! 运行时设置的强类型快照、原子持久化与变更订阅。
//!
//! 领域通过 `state.settings.snapshot()` 读取同一份不可变快照；需要主动刷新缓存时，
//! 用 `subscribe()` 的 watch 接收器等待 `changed()`，再 `borrow_and_update()`。
//! 新增设置项须同时登记 `SettingsValues`、默认值、`KEYS` 和 `normalize_patch` 的校验，
//! 并补充默认值/非法值测试与 Web 设置文档。未知数据库键不属于此服务，既不读取也不覆盖。

use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use lxsc_proto::{
    NetworkConfig, PlatformSpec, Quality, Settings, host::PlatformInfo, validate_platform_id,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Mutex, watch};

use crate::{db::Db, plugins::supervisor::Supervisor};

#[cfg(test)]
mod tests;
mod validation;

/// Go 版以纳秒表示 Duration，因此秒数不能大于此值。
pub(crate) const MAX_CACHE_TTL_SECONDS: u64 = i64::MAX as u64 / 1_000_000_000;

pub(crate) const KEYS: &[&str] = &[
    "searchSources",
    "streamMode",
    "sourceSelection",
    "sourceConcurrency",
    "coverMode",
    "customLyricsURL",
    "customCoverURL",
    "urlCacheTTL",
    "searchCacheTTL",
    "defaultQuality",
    "showBoards",
    "boardSources",
    "boardSelections",
    "boardLimit",
    "boardTrackLimit",
    "artistSongLimit",
    "artistAlbumLimit",
    "searchLimit",
    "publicPlaylists",
    "serverName",
    "pluginMirrorEnabled",
    "pluginMirrorUrl",
    "networkAllowPrivate",
    "networkMaxConcurrent",
    "networkTimeoutMs",
    "networkMaxBodyBytes",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StreamMode {
    Redirect,
    ForceRedirect,
    Proxy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DeliveryMode {
    Redirect,
    Proxy,
}

impl DeliveryMode {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Redirect => "redirect",
            Self::Proxy => "proxy",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SourceSelection {
    Quality,
    Speed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SettingsValues {
    pub(crate) search_sources: Vec<String>,
    pub(crate) stream_mode: StreamMode,
    pub(crate) source_selection: SourceSelection,
    pub(crate) source_concurrency: u32,
    pub(crate) cover_mode: DeliveryMode,
    #[serde(rename = "customLyricsURL")]
    pub(crate) custom_lyrics_url: String,
    #[serde(rename = "customCoverURL")]
    pub(crate) custom_cover_url: String,
    #[serde(rename = "urlCacheTTL")]
    pub(crate) url_cache_ttl: i64,
    #[serde(rename = "searchCacheTTL")]
    pub(crate) search_cache_ttl: u64,
    pub(crate) default_quality: Quality,
    pub(crate) show_boards: bool,
    pub(crate) board_sources: Vec<String>,
    pub(crate) board_selections: std::collections::BTreeMap<String, Vec<String>>,
    // 保留 Go 的键、默认值和校验；完整榜单接口不得用这两个展示偏好截断榜单快照。
    pub(crate) board_limit: u32,
    pub(crate) board_track_limit: u32,
    pub(crate) artist_song_limit: u32,
    pub(crate) artist_album_limit: u32,
    pub(crate) search_limit: u32,
    pub(crate) public_playlists: bool,
    pub(crate) server_name: String,
    pub(crate) plugin_mirror_enabled: bool,
    pub(crate) plugin_mirror_url: String,
    pub(crate) network_allow_private: bool,
    pub(crate) network_max_concurrent: usize,
    pub(crate) network_timeout_ms: u64,
    pub(crate) network_max_body_bytes: usize,
    #[serde(skip)]
    configured: BTreeSet<String>,
}

impl Default for SettingsValues {
    fn default() -> Self {
        let platforms = ["wy", "tx", "kw", "kg", "mg"].map(str::to_owned).to_vec();
        Self {
            search_sources: platforms.clone(),
            stream_mode: StreamMode::Redirect,
            source_selection: SourceSelection::Quality,
            source_concurrency: 3,
            cover_mode: DeliveryMode::Redirect,
            custom_lyrics_url: "https://api.lrc.cx/lyrics".into(),
            custom_cover_url: "https://api.lrc.cx/cover".into(),
            url_cache_ttl: 604_800,
            search_cache_ttl: 600,
            default_quality: Quality::K320,
            show_boards: true,
            board_sources: platforms,
            board_selections: Default::default(),
            board_limit: 3,
            board_track_limit: 30,
            artist_song_limit: 30,
            artist_album_limit: 12,
            search_limit: 20,
            public_playlists: false,
            server_name: "lxsc".into(),
            plugin_mirror_enabled: false,
            plugin_mirror_url: "https://gh-proxy.org/".into(),
            network_allow_private: false,
            network_max_concurrent: 8,
            network_timeout_ms: 60_000,
            network_max_body_bytes: 67_108_864,
            configured: BTreeSet::new(),
        }
    }
}

impl SettingsValues {
    /// 配置标记与数值来自同一快照，避免并发更新时把新标记配到旧数值。
    pub(crate) fn is_configured(&self, key: &str) -> bool {
        self.configured.contains(key)
    }

    pub(crate) fn network(&self, proxy: Option<String>) -> NetworkConfig {
        NetworkConfig {
            proxy,
            allow_private: self.network_allow_private,
            max_concurrent: self.network_max_concurrent,
            timeout_ms: self.network_timeout_ms,
            max_body_bytes: self.network_max_body_bytes,
        }
    }

    /// 列表未被管理员显式保存时，在默认五平台后追加就绪插件的自定义平台。
    /// 显式的空列表表示全部关闭；停用或故障的平台永远不会出现在结果中。
    pub(crate) fn search_platforms(&self, ready: &[PlatformSpec]) -> Vec<PlatformInfo> {
        self.ordered_platforms(&self.search_sources, "searchSources", ready)
    }

    pub(crate) fn board_platforms(&self, ready: &[PlatformSpec]) -> Vec<PlatformInfo> {
        if !self.show_boards {
            return Vec::new();
        }
        self.ordered_platforms(&self.board_sources, "boardSources", ready)
    }

    fn ordered_platforms(
        &self,
        configured: &[String],
        key: &str,
        ready: &[PlatformSpec],
    ) -> Vec<PlatformInfo> {
        let mut ordered = configured.to_vec();
        if !self.configured.contains(key) {
            for platform in ready {
                if !ordered.contains(&platform.id) {
                    ordered.push(platform.id.clone());
                }
            }
        }
        ordered
            .iter()
            .filter_map(|id| {
                ready
                    .iter()
                    .find(|platform| &platform.id == id)
                    .map(|platform| PlatformInfo {
                        id: platform.id.clone(),
                        name: platform.name.clone(),
                    })
            })
            .collect()
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum SettingsError {
    #[error("{0}")]
    Invalid(String),
    #[error("运行时设置存储失败")]
    Internal(#[from] anyhow::Error),
    #[error("宿主正在退出，不能修改运行时设置")]
    Closed,
    #[error("设置已保存，但部分插件网络配置下发失败；重启插件后会应用新配置")]
    Network(anyhow::Error),
}

#[derive(Clone)]
pub(crate) struct SettingsService(Arc<Shared>);

struct Shared {
    db: Db,
    supervisor: Supervisor,
    proxy: Option<String>,
    current: watch::Sender<Arc<SettingsValues>>,
    write: Mutex<()>,
    closed: AtomicBool,
}

impl SettingsService {
    pub(crate) async fn load(
        db: Db,
        supervisor: Supervisor,
        proxy: Option<String>,
    ) -> Result<Self, SettingsError> {
        let mut patch = Settings::new();
        for (key, raw) in db.runtime_settings().await? {
            // 只处理登记键，插件/其它领域保存的值不必是 JSON。
            if KEYS.contains(&key.as_str()) {
                let value = serde_json::from_str(&raw).map_err(|_| {
                    SettingsError::Invalid(format!("数据库中的 {key} 不是有效 JSON，请修正此设置"))
                })?;
                patch.insert(key, value);
            }
        }
        let values = apply_patch(&SettingsValues::default(), normalize_patch(patch)?)?;
        // 插件尚未启动，首次 configure 就使用已保存的数值。
        supervisor
            .set_network(values.network(proxy.clone()))
            .await?;
        let (current, _) = watch::channel(Arc::new(values));
        Ok(Self(Arc::new(Shared {
            db,
            supervisor,
            proxy,
            current,
            write: Mutex::new(()),
            closed: AtomicBool::new(false),
        })))
    }

    pub(crate) fn snapshot(&self) -> Arc<SettingsValues> {
        self.0.current.borrow().clone()
    }

    /// watch 合并连续变更，接收者总能取得最新快照；不会因慢接收者阻塞写入。
    #[allow(dead_code, reason = "H4 可通过此接缝订阅音源与网络设置变更")]
    pub(crate) fn subscribe(&self) -> watch::Receiver<Arc<SettingsValues>> {
        self.0.current.subscribe()
    }

    /// 全量校验后在同一个写事务中保存 patch，再发布快照并更新插件网络。
    /// 请求取消不会留下“数据库已提交、内存未发布”的半次变更。
    pub(crate) async fn update(
        &self,
        patch: Settings,
    ) -> Result<Arc<SettingsValues>, SettingsError> {
        let patch = normalize_patch(patch)?;
        let service = self.clone();
        tokio::spawn(async move { service.commit(patch).await })
            .await
            .map_err(|error| SettingsError::Internal(error.into()))?
    }

    pub(crate) fn request_stop(&self) {
        self.0.closed.store(true, Ordering::Release);
    }

    /// 正常退出先拒绝排队写入，再等待当前提交/下发完成，避免旧宿主在重启后迟到落库。
    pub(crate) async fn shutdown(&self) {
        self.request_stop();
        let _write = self.0.write.lock().await;
    }

    async fn commit(&self, patch: Settings) -> Result<Arc<SettingsValues>, SettingsError> {
        let _write = self.0.write.lock().await;
        if self.0.closed.load(Ordering::Acquire) {
            return Err(SettingsError::Closed);
        }
        let ready = self.0.supervisor.ready_platforms();
        for key in ["searchSources", "boardSources"] {
            if let Some(Value::Array(ids)) = patch.get(key) {
                for id in ids {
                    if !ready
                        .iter()
                        .any(|platform| Some(platform.id.as_str()) == id.as_str())
                    {
                        return Err(SettingsError::Invalid(format!(
                            "{key} 包含未就绪或未启用的平台"
                        )));
                    }
                }
            }
        }
        if let Some(Value::Object(selections)) = patch.get("boardSelections")
            && selections
                .keys()
                .any(|id| !ready.iter().any(|platform| &platform.id == id))
        {
            return Err(SettingsError::Invalid(
                "boardSelections 包含未就绪或未启用的平台".into(),
            ));
        }
        let previous = self.snapshot();
        let next = Arc::new(apply_patch(&previous, patch.clone())?);
        if next == previous {
            return Ok(previous);
        }
        self.0.db.save_runtime_settings(patch).await?;
        self.0.current.send_replace(next.clone());
        if next.network(self.0.proxy.clone()) != previous.network(self.0.proxy.clone()) {
            self.0
                .supervisor
                .set_network(next.network(self.0.proxy.clone()))
                .await
                .map_err(SettingsError::Network)?;
        }
        Ok(next)
    }
}

fn apply_patch(current: &SettingsValues, patch: Settings) -> Result<SettingsValues, SettingsError> {
    let mut values = serde_json::to_value(current).map_err(anyhow::Error::from)?;
    let object = values.as_object_mut().expect("设置快照始终是对象");
    let mut configured = current.configured.clone();
    for (key, value) in patch {
        configured.insert(key.clone());
        object.insert(key, value);
    }
    let mut next: SettingsValues = serde_json::from_value(values).map_err(anyhow::Error::from)?;
    next.configured = configured;
    Ok(next)
}

fn normalize_patch(mut patch: Settings) -> Result<Settings, SettingsError> {
    for (key, value) in &mut patch {
        let invalid = |reason: &str| SettingsError::Invalid(format!("{key} {reason}"));
        match key.as_str() {
            "searchSources" | "boardSources" => {
                let list = value
                    .as_array()
                    .ok_or_else(|| invalid("必须是平台字符串数组"))?;
                let mut unique = Vec::new();
                for item in list {
                    let id = item
                        .as_str()
                        .ok_or_else(|| invalid("必须是平台字符串数组"))?
                        .trim();
                    if !validate_platform_id(id) {
                        return Err(invalid("包含格式无效的平台标识"));
                    }
                    if !unique.contains(&json!(id)) {
                        unique.push(json!(id));
                    }
                }
                *value = Value::Array(unique);
            }
            "boardSelections" => {
                let selections = value
                    .as_object_mut()
                    .ok_or_else(|| invalid("必须是平台到榜单 ID 数组的对象"))?;
                for (platform, ids) in selections {
                    if !validate_platform_id(platform) {
                        return Err(invalid("包含格式无效的平台标识"));
                    }
                    let list = ids
                        .as_array()
                        .ok_or_else(|| invalid("每个平台的榜单选择必须是数组，清空请使用 []"))?;
                    let mut unique = Vec::new();
                    for id in list {
                        let id = id
                            .as_str()
                            .ok_or_else(|| invalid("榜单 ID 必须是字符串"))?
                            .trim();
                        if id.is_empty() || id == "0" {
                            return Err(invalid("榜单 ID 不能为空或为 0"));
                        }
                        if !unique.contains(&json!(id)) {
                            unique.push(json!(id));
                        }
                    }
                    *ids = Value::Array(unique);
                }
            }
            "streamMode" => check_enum(value, &["redirect", "force_redirect", "proxy"], key)?,
            "coverMode" => check_enum(
                value,
                &[
                    DeliveryMode::Redirect.as_str(),
                    DeliveryMode::Proxy.as_str(),
                ],
                key,
            )?,
            "sourceSelection" => check_enum(value, &["quality", "speed"], key)?,
            "sourceConcurrency" => check_integer(value, 1, 10, key)?,
            "boardLimit" => check_integer(value, 1, 20, key)?,
            "boardTrackLimit" | "artistSongLimit" | "searchLimit" => {
                check_integer(value, 1, 100, key)?
            }
            "artistAlbumLimit" => check_integer(value, 1, 50, key)?,
            "searchCacheTTL" => check_integer(value, 0, MAX_CACHE_TTL_SECONDS, key)?,
            "urlCacheTTL" => {
                if !value
                    .as_i64()
                    .is_some_and(|number| [-1, 0, 86_400, 604_800, 2_592_000].contains(&number))
                {
                    return Err(invalid("只能为 -1、0、86400、604800 或 2592000（秒）"));
                }
            }
            "defaultQuality" => {
                let quality: Quality = serde_json::from_value(value.clone())
                    .map_err(|_| invalid("不是协议 4.4 支持的音质"))?;
                *value = json!(quality);
            }
            "showBoards" | "publicPlaylists" | "pluginMirrorEnabled" | "networkAllowPrivate" => {
                if !value.is_boolean() {
                    return Err(invalid("必须是布尔值"));
                }
            }
            "serverName" => {
                let name = value.as_str().ok_or_else(|| invalid("必须是字符串"))?;
                if name.trim().is_empty() || name.len() > 200 {
                    return Err(invalid("不能为空白且不能超过 200 字节"));
                }
            }
            "pluginMirrorUrl" => {
                let url = value.as_str().ok_or_else(|| invalid("必须是字符串"))?;
                *value = Value::String(validation::normalize_plugin_mirror(url).map_err(&invalid)?);
            }
            "customLyricsURL" | "customCoverURL" => {
                let url = value
                    .as_str()
                    .ok_or_else(|| invalid("必须是 HTTP(S) 接口模板字符串"))?
                    .trim();
                validation::validate_template(url).map_err(&invalid)?;
                *value = json!(url);
            }
            // 限制管理员误配引起的内存或任务膨胀；协议没有给范围，采用有界正整数。
            "networkMaxConcurrent" => check_integer(value, 1, 256, key)?,
            "networkTimeoutMs" => check_integer(value, 1, 600_000, key)?,
            "networkMaxBodyBytes" => check_integer(value, 1, 268_435_456, key)?,
            _ => return Err(invalid("是未知的运行时设置")),
        }
    }
    Ok(patch)
}

fn check_integer(
    value: &Value,
    minimum: u64,
    maximum: u64,
    key: &str,
) -> Result<(), SettingsError> {
    if !value
        .as_u64()
        .is_some_and(|number| (minimum..=maximum).contains(&number))
    {
        return Err(SettingsError::Invalid(format!(
            "{key} 必须是 {minimum}–{maximum} 范围内的整数"
        )));
    }
    Ok(())
}

fn check_enum(value: &Value, allowed: &[&str], key: &str) -> Result<(), SettingsError> {
    if !value.as_str().is_some_and(|value| allowed.contains(&value)) {
        return Err(SettingsError::Invalid(format!(
            "{key} 必须是 {} 中的一项",
            allowed.join(" / ")
        )));
    }
    Ok(())
}
