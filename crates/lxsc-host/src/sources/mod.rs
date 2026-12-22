//! 音源实例管理：加密存储、装载句柄、先验证后切换、调度与补充元数据。

mod backend;
mod dispatch;
mod instances;
mod lifecycle;
mod schedule;
mod statistics;
#[cfg(test)]
pub(crate) mod tests;
mod updates;

use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc, Mutex, RwLock, Weak,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::StreamExt;
use lxsc_proto::{
    ErrorCode, FieldType, InstanceMode, Lyrics, PluginError, PluginKind, Quality, Settings,
    SourceRole, Track, TrackMediaRequest,
    source::{
        InstanceCapability, LoadInstanceRequest, LoadInstanceResponse, MusicUrlRequest,
        MusicUrlResponse, SourceAction,
    },
};
use percent_encoding::percent_decode_str;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::{
    sync::{Mutex as AsyncMutex, Semaphore, broadcast, watch},
    time::{Instant, MissedTickBehavior, interval},
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::{
    catalog::SourceMetadata,
    db::{Db, SourceDispatchSlot, SourceDispatchView, SourceInstance, SourceView, now_ms},
    outbound::OutboundClient,
    plugins::{
        client::CallError,
        supervisor::{PluginEvent, PluginState, Supervisor},
    },
    secret::{SecretBox, decrypt_fields, encrypt_fields, random_token, redact_fields},
};
use backend::{Backend, PluginBackend, PluginView};
pub(crate) use schedule::{HealthTier, SchedulePause, ScheduleStatus};
use schedule::{Outcome, Scheduler};
pub(crate) use statistics::CallStatistics;
pub(crate) use statistics::text as statistics_text;

#[derive(Debug, Clone)]
pub(crate) struct SourceError(pub(crate) PluginError, bool);
impl std::fmt::Display for SourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}
impl std::error::Error for SourceError {}
impl SourceError {
    pub(crate) fn new(code: ErrorCode, message: &'static str) -> Self {
        Self(
            PluginError::new(code.clone(), message),
            code != ErrorCode::Timeout,
        )
    }
    pub(crate) fn bad_request(message: &'static str) -> Self {
        Self::new(ErrorCode::BadRequest, message)
    }
    pub(crate) fn unavailable() -> Self {
        Self::new(ErrorCode::Unavailable, "音源插件尚未就绪")
    }
    pub(crate) fn conflict() -> Self {
        Self::new(
            ErrorCode::Conflict,
            "音源内容或运行实例已变化，请重新读取后再试",
        )
    }
    pub(crate) fn busy() -> Self {
        let mut error = PluginError::new(ErrorCode::Busy, "音源更新任务繁忙，请稍后重试");
        error.retry_after_ms = Some(2000);
        Self(error, true)
    }
    fn database(error: anyhow::Error) -> Self {
        tracing::error!(%error,"音源数据库操作失败");
        Self::new(ErrorCode::Internal, "音源数据操作失败")
    }
    fn call(error: CallError) -> Self {
        // 插件明确返回 upstream/timeout 仍表示控制面有回应；通信断连和宿主截止才计静默。
        let responded = !matches!(error, CallError::Timeout | CallError::Transport(_));
        let mut error = match error {
            CallError::Timeout => PluginError::new(ErrorCode::Timeout, "音源调用超时"),
            CallError::Remote { mut error, .. } => {
                if matches!(error.code, ErrorCode::Unknown(_)) {
                    error.code = ErrorCode::Internal;
                }
                error.message = "音源未能返回有效结果".into();
                // 细分原因只保留协议白名单内的机器类别，不回显插件提供的任意文本。
                error.reason = error
                    .reason
                    .as_deref()
                    .and_then(lxsc_proto::source::reason::known)
                    .map(str::to_owned);
                error
            }
            CallError::InvalidHandle | CallError::InvalidResponse(_) => {
                PluginError::new(ErrorCode::InvalidResponse, "音源响应不符合协议")
            }
            CallError::Unsupported => {
                PluginError::new(ErrorCode::Unsupported, "音源没有声明此能力")
            }
            CallError::Transport(_) => PluginError::new(ErrorCode::Upstream, "音源插件通信失败"),
        };
        error.retry_after_ms = error.retry_after_ms.map(|ms| ms.min(300_000));
        Self(error, responded)
    }
    pub(crate) fn stops_lane(&self) -> bool {
        matches!(
            self.0.code,
            ErrorCode::Auth
                | ErrorCode::RateLimited
                | ErrorCode::Upstream
                | ErrorCode::InvalidResponse
                | ErrorCode::Timeout
                | ErrorCode::Unavailable
                | ErrorCode::Busy
        )
    }
    fn outcome(&self) -> Outcome {
        if matches!(
            self.0.code,
            ErrorCode::NoQuality
                | ErrorCode::NotFound
                | ErrorCode::Busy
                | ErrorCode::Unavailable
                | ErrorCode::Conflict
        ) {
            Outcome::Ignore
        } else {
            Outcome::StrongFail
        }
    }
}

impl From<SchedulePause> for SourceError {
    fn from(_: SchedulePause) -> Self {
        Self::unavailable()
    }
}

#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DispatchSlotPatch {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub role: Option<SourceRole>,
    #[serde(default)]
    pub tier: Option<i64>,
}
impl DispatchSlotPatch {
    fn is_empty(&self) -> bool {
        self.enabled.is_none() && self.role.is_none() && self.tier.is_none()
    }
}

#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DispatchPatch {
    #[serde(default)]
    pub default: Option<DispatchSlotPatch>,
    #[serde(default)]
    pub tx: Option<DispatchSlotPatch>,
}
impl DispatchPatch {
    fn has_changes(&self) -> bool {
        self.default.as_ref().is_some_and(|slot| !slot.is_empty())
            || self.tx.as_ref().is_some_and(|slot| !slot.is_empty())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CreateInstance {
    pub plugin_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default = "enabled_default")]
    pub enabled: bool,
    #[serde(default, rename = "payloadB64")]
    pub payload_b64: Option<String>,
    #[serde(default)]
    pub fields: Settings,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub auto_update: bool,
    /// 省略或 null 跟随插件清单角色。
    #[serde(default)]
    pub role: Option<SourceRole>,
    /// 省略或 null 为第 1 层。
    #[serde(default)]
    pub tier: Option<i64>,
    /// 分区调度覆盖：default 用于其他平台，tx 专用于 QQ 音乐。
    #[serde(default)]
    pub dispatch: Option<DispatchPatch>,
}
fn enabled_default() -> bool {
    true
}

pub(crate) const MIN_TIER: u8 = 1;
pub(crate) const MAX_TIER: u8 = 9;

fn dispatch_tier(tier: Option<i64>) -> Result<Option<u8>, SourceError> {
    tier.map(|tier| {
        u8::try_from(tier)
            .ok()
            .filter(|tier| (MIN_TIER..=MAX_TIER).contains(tier))
            .ok_or_else(|| SourceError::bad_request("调度层级必须是 1–9 的整数"))
    })
    .transpose()
}
fn manifest_role(plugin: &PluginView) -> SourceRole {
    plugin.manifest.source.as_ref().unwrap().role
}
/// 与插件清单一致的角色存为 None，之后插件默认角色变化时仍跟随清单。
fn role_override(role: SourceRole, plugin: &PluginView) -> Option<SourceRole> {
    (role != manifest_role(plugin)).then_some(role)
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InstancePatch {
    pub name: Option<String>,
    pub enabled: Option<bool>,
    #[serde(rename = "payloadB64")]
    pub payload_b64: Option<String>,
    #[serde(default)]
    pub fields: Settings,
    // 空串清除 URL；省略或 null 不改。
    pub url: Option<String>,
    pub auto_update: Option<bool>,
    // 调度设置；省略或 null 不改。只改调度设置时不重装、不改内容指纹。
    pub role: Option<SourceRole>,
    pub tier: Option<i64>,
    #[serde(default)]
    pub dispatch: Option<DispatchPatch>,
}
impl InstancePatch {
    fn dispatch_only(&self) -> bool {
        (self.role.is_some()
            || self.tier.is_some()
            || self
                .dispatch
                .as_ref()
                .is_some_and(DispatchPatch::has_changes))
            && self.name.is_none()
            && self.enabled.is_none()
            && self.payload_b64.is_none()
            && self.fields.is_empty()
            && self.url.is_none()
            && self.auto_update.is_none()
    }
}

#[derive(Clone)]
pub(crate) struct Candidate {
    pub id: String,
    pub plugin_id: String,
    pub name: String,
    pub fingerprint: String,
    pub role: SourceRole,
    pub tier: u8,
    pub health: HealthTier,
    pub score: f64,
    pub hedge_delay: Duration,
    pub capabilities: Vec<InstanceCapability>,
    pub created_at: i64,
}
impl Candidate {
    pub(crate) fn supports(&self, platform: &str, action: SourceAction) -> bool {
        self.capabilities
            .iter()
            .any(|c| c.platform == platform && c.actions.contains(&action))
    }
    pub(crate) fn qualities(&self, platform: &str) -> Vec<Quality> {
        self.capabilities
            .iter()
            .filter(|c| c.platform == platform && c.actions.contains(&SourceAction::MusicUrl))
            .flat_map(|c| c.qualities.iter().copied())
            .collect()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NameUpdate {
    Preserve,
    Automatic,
    OnLoad,
}
impl NameUpdate {
    fn for_reload(record: &SourceInstance, plugin: &PluginView) -> Self {
        let meta_name = record.meta.name.as_deref().and_then(clean_optional_name);
        let plugin_name = clean_optional_name(&plugin.manifest.name);
        if meta_name.as_deref() == Some(record.name.as_str())
            || plugin_name.as_deref() == Some(record.name.as_str())
        {
            Self::OnLoad
        } else {
            Self::Preserve
        }
    }
}

struct Loaded {
    handle: String,
    epoch: Option<u64>,
    record: SourceInstance,
    plaintext: Settings,
}

#[derive(Clone)]
pub(crate) struct Sources(Arc<Services>);

/// 占用覆盖取链、音质校验与探测；取消/本机失败也必须释放半开试探。
pub(crate) struct ScheduleCallGuard {
    sources: Sources,
    id: String,
    platform: String,
    action: String,
    token: Option<u64>,
}
impl Drop for ScheduleCallGuard {
    fn drop(&mut self) {
        if let Some(token) = self.token {
            self.sources.0.scheduler.lock().unwrap().release(
                &self.id,
                &self.platform,
                &self.action,
                token,
            );
        }
    }
}

struct Services {
    db: Db,
    secret_box: SecretBox,
    backend: Arc<dyn Backend>,
    outbound: OutboundClient,
    records: RwLock<BTreeMap<String, SourceInstance>>,
    last_created: AtomicI64,
    loaded: RwLock<BTreeMap<String, Arc<Loaded>>>,
    operations: Mutex<HashMap<String, Weak<AsyncMutex<()>>>>,
    scheduler: Mutex<Scheduler>,
    statistics: Mutex<BTreeMap<String, statistics::Statistics>>,
    events: Mutex<Option<broadcast::Receiver<PluginEvent>>>,
    changed: watch::Sender<u64>,
    updates: Arc<Semaphore>,
    checks: Mutex<std::collections::HashSet<String>>,
    flush: AsyncMutex<()>,
    started: AtomicBool,
    stop: CancellationToken,
    tasks: TaskTracker,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SourcePlugin {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub enabled: bool,
    pub state: String,
    pub source: lxsc_proto::SourceManifest,
    pub instances: Vec<SourceView>,
}

impl Sources {
    pub(crate) async fn new(
        db: Db,
        secret_box: SecretBox,
        supervisor: Supervisor,
        outbound: OutboundClient,
    ) -> Result<Self, SourceError> {
        let events = supervisor.subscribe_events();
        Self::assemble(
            db,
            secret_box,
            Arc::new(PluginBackend(supervisor)),
            outbound,
            Some(events),
        )
        .await
    }
    async fn assemble(
        db: Db,
        secret_box: SecretBox,
        backend: Arc<dyn Backend>,
        outbound: OutboundClient,
        events: Option<broadcast::Receiver<PluginEvent>>,
    ) -> Result<Self, SourceError> {
        let records = db.source_instances().await.map_err(SourceError::database)?;
        let last_created = records
            .iter()
            .map(|record| record.created_at)
            .max()
            .unwrap_or(0);
        let mut scheduler = Scheduler::default();
        for record in &records {
            scheduler.register(&record.id, &record.fingerprint);
        }
        for (id, raw) in db.source_schedules().await.map_err(SourceError::database)? {
            if !scheduler.restore(&id, &raw, now_ms()) {
                db.delete_source_schedule(&id)
                    .await
                    .map_err(SourceError::database)?;
            }
        }
        Ok(Self(Arc::new(Services {
            db,
            secret_box,
            backend,
            outbound,
            records: RwLock::new(records.into_iter().map(|r| (r.id.clone(), r)).collect()),
            last_created: AtomicI64::new(last_created),
            loaded: RwLock::default(),
            operations: Mutex::default(),
            scheduler: Mutex::new(scheduler),
            statistics: Mutex::default(),
            events: Mutex::new(events),
            changed: watch::channel(0).0,
            updates: Arc::new(Semaphore::new(2)),
            checks: Mutex::default(),
            flush: AsyncMutex::new(()),
            started: AtomicBool::new(false),
            stop: CancellationToken::new(),
            tasks: TaskTracker::new(),
        })))
    }

    fn next_created_at(&self) -> i64 {
        let now = now_ms();
        let previous = self
            .0
            .last_created
            .try_update(Ordering::AcqRel, Ordering::Acquire, |previous| {
                Some(now.max(previous.saturating_add(1)))
            })
            .unwrap_or_else(|previous| previous);
        now.max(previous.saturating_add(1))
    }

    /// 在插件发现之前启动通知消费；任务只长期持有 Weak，不产生服务引用环。
    pub(crate) fn start(&self) {
        if self.0.started.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(mut events) = self.0.events.lock().unwrap().take() {
            let weak = Arc::downgrade(&self.0);
            let stop = self.0.stop.clone();
            self.0.tasks.spawn(async move {
                loop {
                    let event=tokio::select!{biased;()=stop.cancelled()=>break,event=events.recv()=>event};
                    let Some(shared)=weak.upgrade() else{break;};let service=Self(shared);
                    match event {
                        Ok(event) if event.kind==PluginKind::Source=>{
                            if event.state == PluginState::Removed {
                                service.plugin_removed(&event.id);
                            } else {
                                let task_service = service.clone();
                                service.0.tasks.spawn(async move {
                                    if event.state == PluginState::Ready {
                                        if let Err(error)=task_service.reload_plugin(&event.id).await{tracing::warn!(plugin_id=event.id,code=%error.0.code,"音源实例恢复未完成");}
                                    } else {task_service.plugin_stopped(&event.id).await;}
                                });
                            }
                        },
                        Err(broadcast::error::RecvError::Lagged(_))=>{
                            let task_service = service.clone();
                            service.0.tasks.spawn(async move { task_service.reconcile().await; });
                        },
                        Err(broadcast::error::RecvError::Closed)=>break,
                        _=>{},
                    }
                }
            });
        }
        let weak = Arc::downgrade(&self.0);
        let stop = self.0.stop.clone();
        self.0.tasks.spawn(async move {
            let mut tick = interval(Duration::from_secs(1));
            tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
            let mut n = 0u32;
            loop {
                tokio::select! {biased;()=stop.cancelled()=>break,_=tick.tick()=>{}};
                let Some(shared) = weak.upgrade() else {
                    break;
                };
                let service = Self(shared);
                service.flush_schedules().await;
                if n.is_multiple_of(30) {
                    service.run_updates();
                }
                n = n.wrapping_add(1);
            }
        });
    }
    pub(crate) fn request_stop(&self) {
        self.0.stop.cancel();
    }
    pub(crate) async fn shutdown(&self) {
        self.request_stop();
        self.0.tasks.close();
        self.0.tasks.wait().await;
        self.flush_schedules().await;
    }
    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.0.changed.subscribe()
    }
    fn changed(&self) {
        self.0.changed.send_modify(|v| *v = v.wrapping_add(1));
    }
    fn operation(&self, id: &str) -> Arc<AsyncMutex<()>> {
        let mut operations = self.0.operations.lock().unwrap();
        operations.retain(|_, gate| gate.strong_count() != 0);
        if let Some(gate) = operations.get(id).and_then(Weak::upgrade) {
            return gate;
        }
        let gate = Arc::new(AsyncMutex::new(()));
        operations.insert(id.into(), Arc::downgrade(&gate));
        gate
    }
    fn plugin(&self, id: &str) -> Result<PluginView, SourceError> {
        self.0
            .backend
            .plugin(id)
            .ok_or_else(|| SourceError::new(ErrorCode::NotFound, "音源插件不存在"))
    }
    fn record(&self, id: &str) -> Result<SourceInstance, SourceError> {
        self.0
            .records
            .read()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| SourceError::new(ErrorCode::NotFound, "音源实例不存在"))
    }
    fn statistics(&self, id: &str) -> statistics::Statistics {
        self.0
            .statistics
            .lock()
            .unwrap()
            .entry(id.into())
            .or_insert_with(|| statistics::Statistics::new(now_ms()))
            .clone()
    }

    /// 配置身份不包含句柄、PID、密文随机数或装载时间，普通重启可复用直链。
    pub(crate) fn cache_key(&self) -> String {
        let plugins = self.0.backend.plugins();
        let records = self.0.records.read().unwrap();
        let mut hash = Sha256::new();
        for plugin in plugins {
            hash.update(plugin.manifest.id.as_bytes());
            hash.update(plugin.manifest.version.as_bytes());
            hash.update([u8::from(plugin.enabled)]);
        }
        for record in records.values() {
            hash.update(record.id.as_bytes());
            hash.update(record.plugin_id.as_bytes());
            hash.update(record.fingerprint.as_bytes());
            hash.update([u8::from(record.enabled)]);
            hash.update(serde_json::to_vec(&record.capabilities).expect("协议能力可序列化"));
            // 调度角色、层级与单边开关改变选源顺序，旧直链、换源结论和失败缓存都须作废。
            let encode_role = |role: Option<SourceRole>| match role {
                None => 0,
                Some(SourceRole::Normal) => 1,
                Some(SourceRole::Fallback) => 2,
            };
            hash.update([
                encode_role(record.role),
                record.tier,
                u8::from(record.dispatch_enabled),
                u8::from(record.tx_enabled),
                encode_role(record.tx_role),
                record.tx_tier,
            ]);
        }
        hex::encode(hash.finalize())
    }

    pub(crate) fn view(&self, id: &str) -> Result<SourceView, SourceError> {
        let record = self.record(id)?;
        self.redact(&record)
    }
    fn redact(&self, r: &SourceInstance) -> Result<SourceView, SourceError> {
        let plugin = self.plugin(&r.plugin_id)?;
        let spec = &plugin.manifest.source.as_ref().unwrap().instance;
        let fields = redact_fields(&spec.fields, &r.fields).map_err(|_| {
            SourceError::new(ErrorCode::Internal, "音源字段脱敏失败，请重新保存字段")
        })?;
        Ok(SourceView {
            id: r.id.clone(),
            plugin_id: r.plugin_id.clone(),
            name: r.name.clone(),
            enabled: r.enabled,
            payload_bytes: r.payload.as_ref().map(Vec::len),
            fields,
            fingerprint: r.fingerprint.clone(),
            meta: r.meta.clone(),
            capabilities: r.capabilities.clone(),
            state: r.state.clone(),
            error: r.error.clone(),
            url: r.url.clone(),
            auto_update: r.auto_update,
            last_checked_at: r.last_checked_at,
            update_result: r.update_result.clone(),
            update_error: r.update_error.clone(),
            retry_at: r.retry_at,
            next_check_at: updates::next_check(r, now_ms()),
            role: r.role.unwrap_or_else(|| manifest_role(&plugin)),
            tier: r.tier,
            dispatch: SourceDispatchView {
                default: SourceDispatchSlot {
                    enabled: r.dispatch_enabled,
                    role: r.role.unwrap_or_else(|| manifest_role(&plugin)),
                    tier: r.tier,
                },
                tx: SourceDispatchSlot {
                    enabled: r.tx_enabled,
                    role: r.tx_role.unwrap_or_else(|| manifest_role(&plugin)),
                    tier: r.tx_tier,
                },
            },
            created_at: r.created_at,
            updated_at: r.updated_at,
        })
    }
    pub(crate) fn list(&self) -> Result<Vec<SourcePlugin>, SourceError> {
        self.0
            .backend
            .plugins()
            .into_iter()
            .map(|plugin| {
                let mut source = plugin.manifest.source.clone().unwrap();
                for field in &mut source.instance.fields {
                    if field.field_type == FieldType::Secret {
                        field.default = serde_json::Value::Null;
                    }
                }
                let records: Vec<_> = self
                    .0
                    .records
                    .read()
                    .unwrap()
                    .values()
                    .filter(|r| r.plugin_id == plugin.manifest.id)
                    .cloned()
                    .collect();
                Ok(SourcePlugin {
                    id: plugin.manifest.id,
                    name: plugin.manifest.name,
                    version: plugin.manifest.version,
                    description: plugin.manifest.description,
                    enabled: plugin.enabled,
                    state: format!("{:?}", plugin.state).to_lowercase(),
                    source,
                    instances: records
                        .iter()
                        .map(|r| self.redact(r))
                        .collect::<Result<_, _>>()?,
                })
            })
            .collect()
    }
    pub(crate) fn call_statistics(
        &self,
        id: &str,
        hours: u32,
    ) -> Result<CallStatistics, SourceError> {
        self.record(id)?;
        Ok(self.statistics(id).snapshot(now_ms(), hours))
    }
    pub(crate) fn schedule(&self, id: &str) -> Result<Vec<ScheduleStatus>, SourceError> {
        self.record(id)?;
        Ok(self.0.scheduler.lock().unwrap().snapshot(id, now_ms()))
    }
}

pub(crate) fn action_name(action: SourceAction) -> &'static str {
    match action {
        SourceAction::MusicUrl => "musicUrl",
        SourceAction::Lyric => "lyric",
        SourceAction::Pic => "pic",
    }
}
fn clean_optional_name(name: &str) -> Option<String> {
    let name = statistics::text(name, 200);
    (!name.is_empty()).then_some(name)
}
fn clean_name(name: &str) -> Result<String, SourceError> {
    clean_optional_name(name).ok_or_else(|| SourceError::bad_request("实例名称不能为空"))
}
fn decode_payload(
    raw: Option<&str>,
    spec: &lxsc_proto::InstanceSpec,
    draft: bool,
) -> Result<Option<Vec<u8>>, SourceError> {
    match (raw, &spec.payload) {
        (None, None) => Ok(None),
        (None, Some(_)) if draft => Ok(None),
        (None, Some(_)) => Err(SourceError::bad_request("缺少清单要求的 payloadB64")),
        (Some(_), None) => Err(SourceError::bad_request("插件不接收主体内容")),
        (Some(raw), Some(spec)) => {
            if lxsc_proto::base64_decoded_len(raw).is_none_or(|size| size > spec.max_bytes) {
                return Err(SourceError::new(
                    ErrorCode::LimitExceeded,
                    "实例主体不是合法 Base64 或超过插件上限",
                ));
            }
            let bytes = STANDARD
                .decode(raw)
                .map_err(|_| SourceError::bad_request("实例主体不是标准 Base64"))?;
            if bytes.is_empty() {
                return Err(SourceError::bad_request("实例主体不能为空"));
            }
            Ok(Some(bytes))
        }
    }
}
fn validate_loaded(response: &LoadInstanceResponse) -> Result<(), SourceError> {
    if response.validate().is_err()
        || response.capabilities.len() > 128
        || response.capabilities.iter().any(|c| {
            c.actions.is_empty()
                || (c.actions.contains(&SourceAction::MusicUrl) && c.qualities.is_empty())
        })
    {
        return Err(SourceError::new(
            ErrorCode::InvalidResponse,
            "实例能力声明不符合协议",
        ));
    }
    Ok(())
}
fn url_contains_secret(url: &str, fields: &Settings, spec: &[lxsc_proto::FieldSpec]) -> bool {
    let decoded = percent_decode_str(url).decode_utf8_lossy();
    let form_decoded = percent_decode_str(&url.replace('+', " "))
        .decode_utf8_lossy()
        .into_owned();
    spec.iter()
        .filter(|f| f.field_type == FieldType::Secret)
        .filter_map(|f| fields.get(&f.key)?.as_str())
        .filter(|secret| !secret.is_empty())
        .any(|secret| {
            url.contains(secret) || decoded.contains(secret) || form_decoded.contains(secret)
        })
}
fn redact_meta(
    meta: &mut lxsc_proto::source::InstanceMeta,
    fields: &Settings,
    spec: &[lxsc_proto::FieldSpec],
) {
    for value in [
        &mut meta.name,
        &mut meta.description,
        &mut meta.version,
        &mut meta.author,
        &mut meta.homepage,
    ] {
        if let Some(text) = value {
            let cleaned = statistics::text(text, 2048);
            if url_contains_secret(text, fields, spec)
                || url_contains_secret(&cleaned, fields, spec)
            {
                *value = None;
            } else {
                *text = cleaned;
            }
        }
    }
}
