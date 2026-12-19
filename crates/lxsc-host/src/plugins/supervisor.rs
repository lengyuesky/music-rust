//! 管理已解包的本地插件和它们的子进程；不负责安装或音源实例编排。

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    io::ErrorKind,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{
        Arc, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use lxsc_proto::{
    ConfigureRequest, LINUX_AMD64, LINUX_ARM64, Manifest, NetworkConfig, PlatformSpec, PluginKind,
    Settings, validate_segment,
};
use subtle::ConstantTimeEq;
use tokio::{
    fs,
    sync::{Mutex, broadcast},
    task::JoinHandle,
    time::{Instant, MissedTickBehavior, interval_at, sleep},
};
use tokio_util::sync::CancellationToken;

use super::{
    client::{CallError, Connection, PlatformClient, SourceClient},
    process::Process,
};
use crate::{
    db::{Db, PluginRecord, now_ms},
    router::{RESERVED_PREFIXES, matches_prefix},
    secret::{SecretBox, decrypt_fields, encrypt_fields, random_token},
};

#[cfg(test)]
#[path = "supervisor_h1_tests.rs"]
mod h1_tests;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const HANDSHAKE_INTERVAL: Duration = Duration::from_millis(100);
const HEALTH_INTERVAL: Duration = Duration::from_secs(15);
const CRASH_WINDOW: Duration = Duration::from_secs(600);

#[derive(Clone, Copy)]
pub struct PluginTiming {
    /// 仅集成测试缩短退避；生产使用规范规定的四个间隔。
    pub restart_delays: [Duration; 4],
}

impl Default for PluginTiming {
    fn default() -> Self {
        Self {
            restart_delays: [1, 5, 30, 120].map(Duration::from_secs),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginState {
    Disabled,
    Starting,
    Ready,
    Backoff,
    Fault,
    Stopping,
    Removed,
}

/// 生命周期通知不含令牌、设置或连接；慢订阅者应在 Lagged 后重新核对 list()。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginEvent {
    pub id: String,
    pub kind: PluginKind,
    pub state: PluginState,
}

#[derive(Clone, Debug)]
pub struct PluginStatus {
    pub id: String,
    pub kind: PluginKind,
    pub version: String,
    pub enabled: bool,
    pub segment: Option<String>,
    pub root_mount: bool,
    pub state: PluginState,
    pub pid: Option<u32>,
    pub last_error: Option<String>,
}

#[derive(Clone)]
pub(crate) struct PluginEndpoint {
    pub(crate) socket: PathBuf,
    pub(crate) token: String,
    pub(crate) connection: Connection,
}

impl PluginEndpoint {
    pub(crate) fn new(socket: PathBuf, token: String) -> Result<Self> {
        let connection = Connection::new(&socket, &token)?;
        Ok(Self {
            socket,
            token,
            connection,
        })
    }
}

pub(crate) struct Caller {
    pub(crate) id: String,
    pub(crate) kind: PluginKind,
}

pub(crate) struct ServiceRoute {
    pub(crate) id: String,
    pub(crate) segment: String,
    pub(crate) root_paths: Vec<String>,
    pub(crate) endpoint: Option<PluginEndpoint>,
}

#[derive(Clone)]
pub struct Supervisor(Arc<Shared>);

struct Shared {
    db: Db,
    secret_box: SecretBox,
    run_dir: PathBuf,
    host_socket: PathBuf,
    network: RwLock<NetworkConfig>,
    log_level: String,
    timing: PluginTiming,
    views: RwLock<BTreeMap<String, Slot>>,
    // 管理操作串行；运行任务不取得这个锁，避免停止时互等。
    tasks: Mutex<HashMap<String, Task>>,
    shutdown: CancellationToken,
    events: broadcast::Sender<PluginEvent>,
    generations: AtomicU64,
}

struct Task {
    cancel: CancellationToken,
    join: JoinHandle<()>,
}

struct Descriptor {
    manifest: Manifest,
    directory: PathBuf,
    executable: PathBuf,
    socket: PathBuf,
}

struct Slot {
    descriptor: Arc<Descriptor>,
    record: PluginRecord,
    state: PluginState,
    pid: Option<u32>,
    generation: u64,
    last_error: Option<String>,
    endpoint: Option<PluginEndpoint>,
    // 配置更新与首次 configure 同步，避免握手期间丢失变更。
    configure: Arc<Mutex<()>>,
}

impl Slot {
    fn status(&self) -> PluginStatus {
        PluginStatus {
            id: self.record.id.clone(),
            kind: self.record.kind,
            version: self.record.version.clone(),
            enabled: self.record.enabled,
            segment: self.record.segment.clone(),
            root_mount: self.record.root_mount,
            state: self.state,
            pid: self.pid,
            last_error: self.last_error.clone(),
        }
    }

    fn ready_endpoint(&self) -> Option<&PluginEndpoint> {
        if self.record.enabled && self.state == PluginState::Ready {
            self.endpoint.as_ref()
        } else {
            None
        }
    }
}

impl Supervisor {
    pub(crate) fn new(
        db: Db,
        secret_box: SecretBox,
        run_dir: PathBuf,
        proxy: Option<String>,
        log_level: String,
        timing: PluginTiming,
    ) -> Self {
        let network = NetworkConfig {
            proxy,
            ..NetworkConfig::default()
        };
        Self(Arc::new(Shared {
            db,
            secret_box,
            host_socket: run_dir.join("host.sock"),
            run_dir,
            network: RwLock::new(network),
            log_level,
            timing,
            views: RwLock::default(),
            tasks: Mutex::default(),
            shutdown: CancellationToken::new(),
            events: broadcast::channel(256).0,
            generations: AtomicU64::new(1),
        }))
    }

    pub(crate) async fn discover_and_start(&self, plugins: &Path) -> Result<()> {
        let mut tasks = self.0.tasks.lock().await;
        let stored = self
            .0
            .db
            .plugins()
            .await?
            .into_iter()
            .map(|record| (record.id.clone(), record))
            .collect::<HashMap<_, _>>();
        let mut discovered = Vec::new();
        for kind in [
            PluginKind::Source,
            PluginKind::Platform,
            PluginKind::Service,
        ] {
            let mut dir = match fs::read_dir(plugins.join(kind.directory())).await {
                Ok(dir) => dir,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => return Err(error).context("读取插件类型目录失败"),
            };
            while let Some(item) = dir.next_entry().await? {
                if !item.file_type().await?.is_dir() {
                    continue;
                }
                let directory = item.path();
                match descriptor(&directory, kind, &self.0.run_dir).await {
                    Ok(descriptor) => discovered.push(descriptor),
                    Err(error) => {
                        tracing::warn!(path = %directory.display(), %error, "拒绝加载插件")
                    }
                }
            }
        }
        // 已启用的登记项优先于新包；同组用安装时间及 id 固定顺序，独立于文件系统遍历顺序。
        discovered.sort_by(|a, b| {
            let order = |plugin: &Descriptor| {
                stored
                    .get(&plugin.manifest.id)
                    .filter(|record| record.enabled && record.kind == plugin.manifest.kind)
                    .map_or((true, 0), |record| (false, record.installed_at))
            };
            order(a)
                .cmp(&order(b))
                .then_with(|| a.manifest.id.cmp(&b.manifest.id))
        });
        for descriptor in discovered {
            let manifest = &descriptor.manifest;
            let id = &manifest.id;
            if self.status(id).is_some() {
                tracing::warn!(plugin = id, "插件标识重复，忽略后遇到的清单");
                continue;
            }
            let time = now_ms();
            let existing = stored.get(id);
            if existing.is_some_and(|record| record.kind != manifest.kind) {
                tracing::warn!(plugin = id, "清单类型与数据库中的同名插件不一致");
                continue;
            }
            let mut record = existing.cloned().unwrap_or_else(|| PluginRecord {
                id: id.clone(),
                version: manifest.version.clone(),
                kind: manifest.kind,
                enabled: true,
                origin: "local".into(),
                origin_url: None,
                segment: manifest
                    .service
                    .as_ref()
                    .map(|service| service.segment.clone()),
                root_mount: manifest.service.is_some(),
                settings: Settings::default(),
                installed_at: time,
                updated_at: time,
            });
            let original_version = std::mem::replace(&mut record.version, manifest.version.clone());
            if record.segment.is_none() {
                record.segment = manifest
                    .service
                    .as_ref()
                    .map(|service| service.segment.clone());
            }
            let mut last_error = None;
            if record.enabled
                && let Err(error) = self.check_conflicts(&record, manifest)
            {
                tracing::warn!(plugin = id, %error, "拒绝启用插件");
                record.enabled = false;
                last_error = Some(error.to_string());
            }
            let mut state = PluginState::Disabled;
            if original_version != record.version {
                self.0.db.set_plugin_fault(id, None).await?;
            } else if record.enabled
                && existing.is_some()
                && let Some(message) = self.0.db.plugin_fault(id).await?
            {
                state = PluginState::Fault;
                last_error = Some(message);
            }
            if existing
                .is_none_or(|old| old.enabled != record.enabled || old.segment != record.segment)
                || original_version != record.version
            {
                record.updated_at = time;
                self.0.db.upsert_plugin(&record).await?;
            }
            self.0.views.write().unwrap().insert(
                id.clone(),
                Slot {
                    descriptor: Arc::new(descriptor),
                    record,
                    state,
                    pid: None,
                    generation: 0,
                    endpoint: None,
                    last_error,
                    configure: Arc::default(),
                },
            );
        }
        for status in self
            .list()
            .into_iter()
            .filter(|status| status.enabled && status.state != PluginState::Fault)
        {
            self.spawn(&mut tasks, &status.id);
        }
        Ok(())
    }

    pub fn list(&self) -> Vec<PluginStatus> {
        self.0
            .views
            .read()
            .unwrap()
            .values()
            .map(Slot::status)
            .collect()
    }

    /// 清单是只读快照；管理页不得直接序列化其中的 secret 默认值。
    pub fn manifest(&self, id: &str) -> Option<Manifest> {
        self.0
            .views
            .read()
            .unwrap()
            .get(id)
            .map(|slot| slot.descriptor.manifest.clone())
    }

    /// 在启动发现之前订阅，可捕获首次就绪与每次崩溃重启。
    pub fn subscribe_events(&self) -> broadcast::Receiver<PluginEvent> {
        self.0.events.subscribe()
    }

    /// 仅比较相等性的不透明进程代次；不依赖 PID，且不属于配置或缓存身份。
    pub fn generation(&self, id: &str) -> Option<u64> {
        self.0
            .views
            .read()
            .unwrap()
            .get(id)
            .map(|slot| slot.generation)
    }

    pub fn status(&self, id: &str) -> Option<PluginStatus> {
        self.0.views.read().unwrap().get(id).map(Slot::status)
    }

    // 动态安装接缝集中在此；目录与数据库事务由 PluginStore 管理。

    /// 在换目录前停止进程，但保留 enabled、设置和挂载等管理状态。
    pub(crate) async fn suspend(&self, id: &str) -> Result<()> {
        let mut tasks = self.0.tasks.lock().await;
        self.ensure_open()?;
        self.record_and_descriptor(id)?;
        stop_task(tasks.remove(id)).await;
        self.update_state(id, PluginState::Disabled, None, None, None);
        Ok(())
    }

    /// 解包后预检挂载、平台及旧设置与新清单的兼容性，避免无谓停旧进程。
    pub(crate) fn check_install(&self, record: &PluginRecord, manifest: &Manifest) -> Result<()> {
        self.ensure_open()?;
        manifest.validate()?;
        ensure!(
            record.id == manifest.id
                && record.kind == manifest.kind
                && record.version == manifest.version,
            "管理记录与插件清单身份不一致"
        );
        decrypt_fields(&manifest.settings, &record.settings, &self.0.secret_box)?;
        if record.enabled {
            self.check_conflicts(record, manifest)?;
        }
        Ok(())
    }

    /// 加载已经落盘的目录并热注册；启用且未锁定故障时等待首次握手/configure。
    /// 保留数据库故障语义：安装方先清旧故障，回滚方可先恢复原故障再调用本方法。
    pub async fn install_or_replace(&self, directory: &Path, record: PluginRecord) -> Result<()> {
        let mut tasks = self.0.tasks.lock().await;
        self.ensure_open()?;
        let descriptor = descriptor(directory, record.kind, &self.0.run_dir).await?;
        self.check_install(&record, &descriptor.manifest)?;
        if let Some(status) = self.status(&record.id) {
            ensure!(status.kind == record.kind, "同名插件不能跨类型替换");
        }
        let fault = self.0.db.plugin_fault(&record.id).await?;
        let id = record.id.clone();
        let kind = record.kind;
        let initial_state = if fault.is_some() {
            PluginState::Fault
        } else {
            PluginState::Disabled
        };
        let start = record.enabled && fault.is_none();
        stop_task(tasks.remove(&id)).await;
        self.0.views.write().unwrap().insert(
            id.clone(),
            Slot {
                descriptor: Arc::new(descriptor),
                record,
                state: initial_state,
                pid: None,
                endpoint: None,
                last_error: fault,
                generation: 0,
                configure: Arc::default(),
            },
        );
        if start {
            self.spawn(&mut tasks, &id);
            if let Err(error) = self.wait_first_start(&id).await {
                stop_task(tasks.remove(&id)).await;
                self.mark_fault(&id, "插件安装后的首次启动失败".into())
                    .await;
                return Err(error);
            }
        } else {
            // 停用或故障态直接插槽不经过 spawn/update_state，需显式通知订阅者。
            let _ = self.0.events.send(PluginEvent {
                id,
                kind,
                state: initial_state,
            });
        }
        Ok(())
    }

    async fn wait_first_start(&self, id: &str) -> Result<()> {
        let deadline = Instant::now() + HANDSHAKE_TIMEOUT + Duration::from_secs(5);
        loop {
            let status = self.status(id).context("插件注册槽位已被移除")?;
            match status.state {
                PluginState::Ready => return Ok(()),
                PluginState::Backoff
                | PluginState::Fault
                | PluginState::Disabled
                | PluginState::Removed => {
                    bail!(
                        "插件首次启动失败：{}",
                        status.last_error.as_deref().unwrap_or("进程未就绪")
                    );
                }
                PluginState::Starting | PluginState::Stopping => (),
            }
            ensure!(Instant::now() < deadline, "插件首次启动超时");
            sleep(Duration::from_millis(20)).await;
        }
    }

    pub async fn enable(&self, id: &str) -> Result<()> {
        let mut tasks = self.0.tasks.lock().await;
        self.ensure_open()?;
        let (mut record, descriptor) = self.record_and_descriptor(id)?;
        if record.enabled {
            return Ok(());
        }
        record.enabled = true;
        if let Err(error) = self.check_conflicts(&record, &descriptor.manifest) {
            self.0
                .views
                .write()
                .unwrap()
                .get_mut(id)
                .unwrap()
                .last_error = Some(error.to_string());
            return Err(error);
        }
        self.0.db.set_plugin_fault(id, None).await?;
        self.save(record).await?;
        self.spawn(&mut tasks, id);
        Ok(())
    }

    pub async fn disable(&self, id: &str) -> Result<()> {
        let mut tasks = self.0.tasks.lock().await;
        self.ensure_open()?;
        let (mut record, _) = self.record_and_descriptor(id)?;
        if record.enabled {
            record.enabled = false;
            self.save(record).await?;
        }
        stop_task(tasks.remove(id)).await;
        self.update_state(id, PluginState::Disabled, None, None, None);
        Ok(())
    }

    /// 仅停止进程、摘除监管快照并通知消费者；删库与删目录由插件 store 层协调。
    pub async fn remove(&self, id: &str) -> Result<()> {
        let mut tasks = self.0.tasks.lock().await;
        self.ensure_open()?;
        let (record, _) = self.record_and_descriptor(id)?;
        stop_task(tasks.remove(id)).await;
        self.0.views.write().unwrap().remove(id);
        let _ = self.0.events.send(PluginEvent {
            id: id.to_owned(),
            kind: record.kind,
            state: PluginState::Removed,
        });
        Ok(())
    }

    pub async fn restart(&self, id: &str) -> Result<()> {
        let mut tasks = self.0.tasks.lock().await;
        self.ensure_open()?;
        ensure!(
            self.record_and_descriptor(id)?.0.enabled,
            "插件 {id} 未启用"
        );
        stop_task(tasks.remove(id)).await;
        self.0.db.set_plugin_fault(id, None).await?;
        self.spawn(&mut tasks, id);
        Ok(())
    }

    pub async fn set_mount(&self, id: &str, segment: &str, root_mount: bool) -> Result<()> {
        let _tasks = self.0.tasks.lock().await;
        self.ensure_open()?;
        ensure!(validate_segment(segment), "插件路径段格式无效");
        let (mut record, descriptor) = self.record_and_descriptor(id)?;
        ensure!(
            record.kind == PluginKind::Service,
            "只有服务插件可以设置挂载"
        );
        record.segment = Some(segment.to_owned());
        record.root_mount = root_mount;
        if record.enabled {
            self.check_conflicts(&record, &descriptor.manifest)?;
        }
        self.save(record).await
    }

    /// 补丁更新插件设置：省略保留旧值，null 清除覆盖并回落清单默认值。
    /// secret 只写不读，表单不重新提交 secret 时不能丢掉已保存的密钥。
    pub async fn set_settings(&self, id: &str, settings: Settings) -> Result<()> {
        let _tasks = self.0.tasks.lock().await;
        self.ensure_open()?;
        let (mut record, descriptor) = self.record_and_descriptor(id)?;
        let encrypted =
            encrypt_fields(&descriptor.manifest.settings, &settings, &self.0.secret_box)?;
        let gate = self.0.views.read().unwrap()[id].configure.clone();
        let _configure = gate.lock().await;
        for (key, value) in settings {
            if value.is_null() {
                record.settings.remove(&key);
            } else {
                record.settings.insert(key.clone(), encrypted[&key].clone());
            }
        }
        self.save(record).await?;
        self.reconfigure_ready(id).await
    }

    /// 向所有就绪插件发送新的网络配置，并用于后续的启动或重启。
    pub async fn set_network(&self, network: NetworkConfig) -> Result<()> {
        let _tasks = self.0.tasks.lock().await;
        self.ensure_open()?;
        *self.0.network.write().unwrap() = network;
        let mut first_error = Ok(());
        for status in self.list().into_iter().filter(|status| status.enabled) {
            let gate = self.0.views.read().unwrap()[&status.id].configure.clone();
            let _configure = gate.lock().await;
            let result = self.reconfigure_ready(&status.id).await;
            first_error = first_error.and(result);
        }
        first_error
    }

    pub fn source(&self, id: &str) -> Result<SourceClient> {
        let views = self.0.views.read().unwrap();
        let slot = views.get(id).with_context(|| format!("未知的插件 {id}"))?;
        ensure!(
            slot.record.kind == PluginKind::Source,
            "插件 {id} 不是音源插件"
        );
        let endpoint = slot
            .ready_endpoint()
            .with_context(|| format!("音源插件 {id} 尚未就绪"))?;
        Ok(SourceClient::new(endpoint.connection.clone()))
    }

    /// 就绪且启用的平台清单快照；同名平台按插件顺序取首个，不含设置、令牌或连接。
    pub fn ready_platforms(&self) -> Vec<PlatformSpec> {
        let mut seen = std::collections::HashSet::new();
        self.0
            .views
            .read()
            .unwrap()
            .values()
            .filter(|slot| slot.ready_endpoint().is_some())
            .filter_map(|slot| slot.descriptor.manifest.platform.as_ref())
            .flat_map(|manifest| manifest.platforms.iter().cloned())
            .filter(|platform| seen.insert(platform.id.clone()))
            .collect()
    }

    pub fn platform(&self, platform: &str) -> Result<PlatformClient> {
        let views = self.0.views.read().unwrap();
        for slot in views.values() {
            if let Some(endpoint) = slot.ready_endpoint()
                && let Some(spec) = slot
                    .descriptor
                    .manifest
                    .platform
                    .as_ref()
                    .and_then(|spec| spec.platforms.iter().find(|spec| spec.id == platform))
            {
                return Ok(PlatformClient::new(
                    endpoint.connection.clone(),
                    spec.id.clone(),
                    spec.capabilities.clone(),
                ));
            }
        }
        bail!("平台 {platform} 没有就绪的插件")
    }

    pub(crate) fn service_routes(&self) -> Vec<ServiceRoute> {
        self.0
            .views
            .read()
            .unwrap()
            .values()
            .filter(|slot| slot.record.enabled)
            .filter_map(|slot| {
                let service = slot.descriptor.manifest.service.as_ref()?;
                Some(ServiceRoute {
                    id: slot.record.id.clone(),
                    segment: slot.record.segment.clone()?,
                    root_paths: if slot.record.root_mount {
                        service.root_paths.clone()
                    } else {
                        Vec::new()
                    },
                    endpoint: slot.ready_endpoint().cloned(),
                })
            })
            .collect()
    }

    pub(crate) fn authenticate(&self, token: &str) -> Option<Caller> {
        self.0.views.read().unwrap().values().find_map(|slot| {
            let endpoint = slot.endpoint.as_ref()?;
            bool::from(endpoint.token.as_bytes().ct_eq(token.as_bytes())).then(|| Caller {
                id: slot.record.id.clone(),
                kind: slot.record.kind,
            })
        })
    }

    pub(crate) fn request_stop(&self) {
        self.0.shutdown.cancel();
    }

    pub(crate) async fn shutdown(&self) {
        self.request_stop();
        let tasks = std::mem::take(&mut *self.0.tasks.lock().await);
        for task in tasks.into_values() {
            stop_task(Some(task)).await;
        }
    }

    fn check_conflicts(&self, record: &PluginRecord, manifest: &Manifest) -> Result<()> {
        let views = self.0.views.read().unwrap();
        if let Some(platform) = &manifest.platform {
            for slot in views
                .values()
                .filter(|slot| slot.record.enabled && slot.record.id != record.id)
            {
                if let Some(other) = &slot.descriptor.manifest.platform {
                    for spec in &platform.platforms {
                        ensure!(
                            !other.platforms.iter().any(|other| other.id == spec.id),
                            "平台 {} 已由插件 {} 提供",
                            spec.id,
                            slot.record.id
                        );
                    }
                }
            }
        }
        if manifest.service.is_some() {
            ensure!(
                record.segment.as_deref().is_some_and(validate_segment),
                "插件路径段格式无效"
            );
            for path in mount_paths(record, manifest) {
                for reserved in RESERVED_PREFIXES {
                    ensure!(
                        !overlap(&path, reserved),
                        "挂载 {path} 与宿主保留前缀 {reserved} 冲突"
                    );
                }
                for slot in views
                    .values()
                    .filter(|slot| slot.record.enabled && slot.record.id != record.id)
                {
                    for other in mount_paths(&slot.record, &slot.descriptor.manifest) {
                        ensure!(
                            !overlap(&path, &other),
                            "挂载 {path} 与已启用插件 {} 的 {other} 冲突",
                            slot.record.id
                        );
                    }
                }
            }
        }
        Ok(())
    }

    fn ensure_open(&self) -> Result<()> {
        ensure!(!self.0.shutdown.is_cancelled(), "宿主正在退出");
        Ok(())
    }

    fn record_and_descriptor(&self, id: &str) -> Result<(PluginRecord, Arc<Descriptor>)> {
        self.0
            .views
            .read()
            .unwrap()
            .get(id)
            .map(|slot| (slot.record.clone(), slot.descriptor.clone()))
            .with_context(|| format!("未知的插件 {id}"))
    }

    async fn save(&self, mut record: PluginRecord) -> Result<()> {
        record.updated_at = now_ms();
        self.0.db.upsert_plugin(&record).await?;
        self.0
            .views
            .write()
            .unwrap()
            .get_mut(&record.id)
            .unwrap()
            .record = record.clone();
        Ok(())
    }

    async fn reconfigure_ready(&self, id: &str) -> Result<()> {
        let endpoint = self.0.views.read().unwrap()[id].ready_endpoint().cloned();
        if let Some(endpoint) = endpoint {
            endpoint
                .connection
                .configure(&self.configuration(id)?)
                .await?;
        }
        Ok(())
    }

    fn configuration(&self, id: &str) -> Result<ConfigureRequest> {
        let views = self.0.views.read().unwrap();
        let slot = &views[id];
        let settings = decrypt_fields(
            &slot.descriptor.manifest.settings,
            &slot.record.settings,
            &self.0.secret_box,
        )?;
        Ok(ConfigureRequest {
            settings,
            network: self.0.network.read().unwrap().clone(),
        })
    }

    fn spawn(&self, tasks: &mut HashMap<String, Task>, id: &str) {
        self.update_state(id, PluginState::Starting, None, None, None);
        let descriptor = self.0.views.read().unwrap()[id].descriptor.clone();
        let cancel = self.0.shutdown.child_token();
        let supervisor = self.clone();
        let stop = cancel.clone();
        let join = tokio::spawn(async move { supervisor.worker(descriptor, stop).await });
        tasks.insert(id.to_owned(), Task { cancel, join });
    }

    fn update_state(
        &self,
        id: &str,
        state: PluginState,
        pid: Option<u32>,
        endpoint: Option<PluginEndpoint>,
        error: Option<String>,
    ) {
        let mut views = self.0.views.write().unwrap();
        let slot = views.get_mut(id).expect("子进程绑定已登记的插件");
        let changed = slot.state != state;
        if state == PluginState::Starting && endpoint.is_some() {
            slot.generation = self.0.generations.fetch_add(1, Ordering::Relaxed);
        }
        slot.state = state;
        slot.pid = pid;
        slot.endpoint = endpoint;
        slot.last_error = error;
        if changed
            && matches!(
                state,
                PluginState::Ready
                    | PluginState::Stopping
                    | PluginState::Disabled
                    | PluginState::Fault
            )
        {
            let event = PluginEvent {
                id: id.to_owned(),
                kind: slot.record.kind,
                state,
            };
            // 先公布完整状态，再唤醒消费者；广播不等待音源装载或管理操作。
            drop(views);
            let _ = self.0.events.send(event);
        }
    }

    async fn worker(&self, descriptor: Arc<Descriptor>, stop: CancellationToken) {
        let id = &descriptor.manifest.id;
        let mut crashes = VecDeque::new();
        while !stop.is_cancelled() {
            self.update_state(id, PluginState::Starting, None, None, None);
            let exit = self.attempt(&descriptor, &stop).await;
            match exit {
                Exit::Stop => break,
                Exit::Fault(message) => {
                    tracing::error!(plugin = id, %message, "插件进入故障状态");
                    self.mark_fault(id, message).await;
                    return;
                }
                Exit::Crash(message) if !stop.is_cancelled() => {
                    let now = Instant::now();
                    while crashes
                        .front()
                        .is_some_and(|time| now - *time >= CRASH_WINDOW)
                    {
                        crashes.pop_front();
                    }
                    crashes.push_back(now);
                    if crashes.len() > self.0.timing.restart_delays.len() {
                        tracing::error!(plugin = id, %message, "插件反复崩溃，停止自动重启");
                        self.mark_fault(id, message).await;
                        return;
                    }
                    let delay = self.0.timing.restart_delays[crashes.len() - 1];
                    tracing::warn!(plugin = id, delay_ms = delay.as_millis() as u64, %message, "插件崩溃，将自动重启");
                    self.update_state(id, PluginState::Backoff, None, None, Some(message));
                    tokio::select! { () = stop.cancelled() => break, () = sleep(delay) => () }
                }
                Exit::Crash(_) => break,
            }
        }
        self.update_state(id, PluginState::Disabled, None, None, None);
    }

    async fn mark_fault(&self, id: &str, message: String) {
        if let Err(error) = self.0.db.set_plugin_fault(id, Some(&message)).await {
            tracing::error!(plugin = id, %error, "无法持久化插件故障锁定");
        }
        self.update_state(id, PluginState::Fault, None, None, Some(message));
    }

    async fn attempt(&self, descriptor: &Descriptor, stop: &CancellationToken) -> Exit {
        let id = &descriptor.manifest.id;
        if let Err(error) = fs::remove_file(&descriptor.socket).await
            && error.kind() != ErrorKind::NotFound
        {
            return Exit::Crash(format!("无法清理旧套接字：{error}"));
        }
        let endpoint = match PluginEndpoint::new(descriptor.socket.clone(), random_token(32)) {
            Ok(endpoint) => endpoint,
            Err(error) => return Exit::Fault(error.to_string()),
        };
        let connection = endpoint.connection.clone();
        let mut process = match Process::launch(
            &descriptor.executable,
            &descriptor.directory,
            &descriptor.manifest,
            &endpoint,
            &self.0.host_socket,
            &self.0.log_level,
        ) {
            Ok(process) => process,
            Err(error) => return Exit::Crash(format!("无法启动可执行文件：{error}")),
        };
        let pid = process.pid();
        self.update_state(id, PluginState::Starting, pid, Some(endpoint.clone()), None);
        let exit = tokio::select! {
            biased;
            () = stop.cancelled() => Exit::Stop,
            status = process.wait() => Exit::Crash(match status {
                Ok(status) => format!("进程退出：{status}"),
                Err(error) => format!("无法等待插件退出：{error}"),
            }),
            exit = self.monitor(descriptor, &connection, &endpoint, pid) => exit,
        };
        self.update_state(
            id,
            PluginState::Stopping,
            process.pid(),
            Some(endpoint),
            None,
        );
        process.stop(&connection, id).await;
        let _ = fs::remove_file(&descriptor.socket).await;
        self.update_state(id, PluginState::Stopping, None, None, None);
        exit
    }

    async fn monitor(
        &self,
        descriptor: &Descriptor,
        connection: &Connection,
        endpoint: &PluginEndpoint,
        pid: Option<u32>,
    ) -> Exit {
        let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
        let handshake = loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining < Duration::from_millis(1) {
                return Exit::Crash("握手超时".into());
            }
            match connection.handshake(remaining).await {
                Ok(response) => break response,
                Err(CallError::Transport(error)) if error.is_connect() => {
                    sleep(HANDSHAKE_INTERVAL.min(remaining)).await
                }
                Err(CallError::InvalidResponse(message)) => {
                    return Exit::Fault(format!("握手响应不合法：{message}"));
                }
                Err(error) => return Exit::Crash(format!("握手失败：{error}")),
            }
        };
        if let Err(error) = handshake.validate_against(&descriptor.manifest) {
            return Exit::Fault(error.to_string());
        }
        let id = &descriptor.manifest.id;
        {
            let gate = self.0.views.read().unwrap()[id].configure.clone();
            let _configure = gate.lock().await;
            let configuration = match self.configuration(id) {
                Ok(configuration) => configuration,
                Err(_) => return Exit::Fault("插件设置解密或校验失败，请重新保存插件设置".into()),
            };
            if let Err(error) = connection.configure(&configuration).await {
                return Exit::Crash(format!("插件配置失败：{error}"));
            }
            self.update_state(id, PluginState::Ready, pid, Some(endpoint.clone()), None);
        }
        tracing::info!(plugin = id, ?pid, "插件已就绪");
        let mut health = interval_at(Instant::now() + HEALTH_INTERVAL, HEALTH_INTERVAL);
        health.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut failures = 0;
        loop {
            health.tick().await;
            match connection.health().await {
                Ok(()) => failures = 0,
                Err(error) => {
                    failures += 1;
                    if failures >= 3 {
                        return Exit::Crash(format!("连续三次健康检查失败：{error}"));
                    }
                }
            }
        }
    }
}

enum Exit {
    Stop,
    Crash(String),
    Fault(String),
}

async fn stop_task(task: Option<Task>) {
    if let Some(task) = task {
        task.cancel.cancel();
        if let Err(error) = task.join.await {
            tracing::error!(%error, "插件监管任务异常退出");
        }
    }
}

fn mount_paths(record: &PluginRecord, manifest: &Manifest) -> Vec<String> {
    let Some(service) = &manifest.service else {
        return Vec::new();
    };
    let mut paths = vec![format!(
        "/{}",
        record.segment.as_deref().unwrap_or(&service.segment)
    )];
    if record.root_mount {
        paths.extend(service.root_paths.iter().cloned());
    }
    paths
}

fn overlap(left: &str, right: &str) -> bool {
    matches_prefix(left, right) || matches_prefix(right, left)
}

async fn descriptor(directory: &Path, kind: PluginKind, run_dir: &Path) -> Result<Descriptor> {
    let path = directory.join("plugin.json");
    ensure!(
        fs::symlink_metadata(&path).await?.is_file(),
        "plugin.json 必须为普通文件"
    );
    let manifest: Manifest =
        serde_json::from_slice(&fs::read(&path).await?).context("清单 JSON 格式无效")?;
    manifest.validate()?;
    ensure!(
        directory.file_name().and_then(|name| name.to_str()) == Some(manifest.id.as_str()),
        "目录名与清单 id 不一致"
    );
    ensure!(kind == manifest.kind, "插件目录类型与清单 kind 不一致");
    let target = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => LINUX_AMD64,
        ("linux", "aarch64") => LINUX_ARM64,
        _ => bail!("宿主平台未在协议 v1 启用"),
    };
    let entry = manifest
        .entry
        .get(target)
        .with_context(|| format!("清单缺少目标平台 {target} 的入口"))?;
    let mut executable = directory.to_owned();
    for component in Path::new(entry).components() {
        executable.push(component);
        ensure!(
            !fs::symlink_metadata(&executable)
                .await?
                .file_type()
                .is_symlink(),
            "插件入口不得经过符号链接"
        );
    }
    let metadata = fs::metadata(&executable).await?;
    ensure!(
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0,
        "插件入口必须是可执行的普通文件"
    );
    let socket = run_dir.join(format!("{}.sock", manifest.id));
    crate::check_socket_path(&socket)?;
    Ok(Descriptor {
        manifest,
        executable,
        directory: directory.to_owned(),
        socket,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn 管理员api保留前缀拒绝根挂载及祖先而不误伤相邻路径() {
        let directory = tempfile::tempdir_in("/tmp").unwrap();
        let state = crate::AppState::for_test(directory.path()).await;
        for root in ["/api/admin", "/api/admin/diagnostics", "/api"] {
            let manifest: Manifest = serde_json::from_value(serde_json::json!({
                "id": "operator", "name": "运维边界测试", "kind": "service", "version": "1.0.0", "protocol": 1,
                "description": "保留前缀测试", "entry": {"linux-amd64": "bin/plugin"},
                "service": {"segment": "operator", "rootPaths": [root], "label": "测试"}
            })).unwrap();
            let mut record = PluginRecord {
                id: "operator".into(),
                kind: PluginKind::Service,
                version: "1.0.0".into(),
                enabled: true,
                origin: "local".into(),
                origin_url: None,
                segment: Some("operator".into()),
                root_mount: true,
                settings: Settings::new(),
                installed_at: 1,
                updated_at: 1,
            };
            let error = state
                .supervisor
                .check_conflicts(&record, &manifest)
                .unwrap_err();
            assert!(error.to_string().contains("/api/admin"), "{root}: {error}");
            record.root_mount = false;
            assert!(state.supervisor.check_conflicts(&record, &manifest).is_ok());
            record.segment = Some("api".into());
            assert!(
                state
                    .supervisor
                    .check_conflicts(&record, &manifest)
                    .is_err()
            );
        }
        assert!(RESERVED_PREFIXES.contains(&"/api/admin"));
        assert!(!overlap("/api/administer", "/api/admin"));
        assert!(!overlap("/api/public", "/api/admin"));
    }

    #[test]
    fn 路径冲突按整段判断() {
        assert!(overlap("/rest", "/rest/music"));
        assert!(overlap("/rest/music", "/rest"));
        assert!(!overlap("/rest", "/restful"));
    }
}
