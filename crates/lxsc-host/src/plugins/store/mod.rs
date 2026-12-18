//! 插件安装服务：安全暂存、索引下载、管理员单次确认与热生命周期事务。

mod archive;
mod download;
mod index;
mod lifecycle;
#[cfg(test)]
mod tests;

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex as StdMutex, Weak},
    time::Duration,
};

use axum::body::Body;
use lxsc_proto::{Manifest, PROTOCOL_VERSION, PluginIndex, PluginKind, validate_plugin_id};
use reqwest::{Method, Request};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};
use tokio::time::{Instant, interval};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::{
    config::Config,
    db::{Db, PluginRecord, now_ms},
    outbound::{OutboundClient, OutboundError, RequestOptions},
    plugins::supervisor::Supervisor,
    secret::random_token,
};
use archive::Package;
pub(crate) use index::IndexView;

pub(crate) const UPLOAD_MAX_BYTES: usize = 128 * 1024 * 1024;
const INDEX_MAX_BYTES: u64 = 4 * 1024 * 1024;
const INDEX_TIMEOUT: Duration = Duration::from_secs(30);
const PACKAGE_TIMEOUT: Duration = Duration::from_secs(120);
const STAGING_TTL: Duration = Duration::from_secs(600);
// 同时最多四个暂存/处理包；每个压缩与解压各至多 256 MiB，磁盘最坏不超过 2 GiB。
const STAGING_CAPACITY: usize = 4;

pub(crate) type StoreResult<T> = Result<T, StoreError>;

#[derive(Debug, thiserror::Error)]
pub(crate) enum StoreError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    NotFound(&'static str),
    #[error("{0}")]
    Limit(&'static str),
    #[error("插件包上传超过 128 MiB 上限")]
    UploadLimit,
    #[error("{0}")]
    Upstream(&'static str),
    #[error("插件下载或上传超过时限")]
    Timeout,
    #[error("插件暂存容量已满，请确认或取消已有暂存包")]
    Busy,
    #[error("宿主正在退出")]
    Closed,
    #[error("插件安全下载失败")]
    Network(#[from] OutboundError),
    #[error("插件安装内部操作失败")]
    Internal(#[from] anyhow::Error),
    #[error("{0}")]
    RolledBack(&'static str),
    #[error("插件操作失败且自动回滚未完成；插件已停止，恢复目录已保留")]
    Recovery,
}
impl From<std::io::Error> for StoreError {
    fn from(error: std::io::Error) -> Self {
        Self::Internal(error.into())
    }
}

#[derive(Clone)]
pub(crate) struct PluginStore(Arc<Shared>);
struct Shared {
    db: Db,
    supervisor: Supervisor,
    outbound: OutboundClient,
    root: PathBuf,
    staging_dir: PathBuf,
    backup_dir: PathBuf,
    default_index: String,
    staging: Mutex<HashMap<String, Staged>>,
    capacity: Arc<Semaphore>,
    locks: StdMutex<HashMap<String, Weak<Mutex<()>>>>,
    tasks: TaskTracker,
    stop: CancellationToken,
}

struct Staged {
    owner: i64,
    expires: Instant,
    package: Package,
    origin: Origin,
    upgrade: bool,
    previous: Option<PluginRecord>,
    permit: OwnedSemaphorePermit,
}

#[derive(Clone)]
struct Origin {
    kind: &'static str,
    url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct IndexInstall {
    pub(crate) index_url: Option<String>,
    pub(crate) id: String,
    pub(crate) version: String,
    #[serde(default)]
    pub(crate) upgrade: bool,
    #[serde(default)]
    pub(crate) mirror: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Preview {
    pub(crate) confirm_token: String,
    pub(crate) expires_at: i64,
    pub(crate) plugin: PackageInfo,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PackageInfo {
    id: String,
    name: String,
    version: String,
    kind: PluginKind,
    protocol: u32,
    description: String,
    origin: &'static str,
    origin_url: Option<String>,
    upgrade: bool,
    previous_version: Option<String>,
    unpacked_bytes: u64,
}

impl PluginStore {
    pub(crate) async fn new(
        config: &Config,
        db: Db,
        supervisor: Supervisor,
        outbound: OutboundClient,
    ) -> StoreResult<Self> {
        let data_dir = config.data_dir.clone();
        let (root, staging_dir, backup_dir) =
            tokio::task::spawn_blocking(move || lifecycle::prepare_directories(&data_dir))
                .await
                .map_err(|error| StoreError::Internal(error.into()))??;
        let store = Self(Arc::new(Shared {
            db,
            supervisor,
            outbound,
            root,
            staging_dir,
            backup_dir,
            default_index: config.plugin_index.clone(),
            staging: Mutex::default(),
            capacity: Arc::new(Semaphore::new(STAGING_CAPACITY)),
            locks: StdMutex::default(),
            tasks: TaskTracker::new(),
            stop: CancellationToken::new(),
        }));
        let weak = Arc::downgrade(&store.0);
        let stop = store.0.stop.clone();
        store.0.tasks.spawn(async move {
            let mut tick = interval(Duration::from_secs(30));
            loop {
                tokio::select! {
                    biased;
                    () = stop.cancelled() => break,
                    _ = tick.tick() => {
                        let Some(shared) = weak.upgrade() else { break; };
                        if let Err(error) = Self(shared).cleanup_expired().await {
                            tracing::warn!(%error, "清理过期插件暂存失败");
                        }
                    }
                }
            }
        });
        Ok(store)
    }

    /// 所有同 id 的安装、升级、卸载及 Web 管理操作共用这一把锁；弱引用不永久积累。
    pub(crate) async fn lock_plugin(&self, id: &str) -> StoreResult<OwnedMutexGuard<()>> {
        if !validate_plugin_id(id) {
            return Err(StoreError::Invalid("插件 id 格式无效或为保留字".into()));
        }
        let lock = {
            let mut locks = self.0.locks.lock().unwrap();
            locks.retain(|_, value| value.strong_count() > 0);
            let lock = locks.get(id).and_then(Weak::upgrade).unwrap_or_default();
            locks.insert(id.to_owned(), Arc::downgrade(&lock));
            lock
        };
        Ok(lock.lock_owned().await)
    }

    pub(crate) async fn index(&self, url: Option<&str>, mirror: bool) -> StoreResult<IndexView> {
        let (index, url) = self.read_index(url, mirror).await?;
        Ok(index::view(index, url, &self.0.db.plugins().await?))
    }

    async fn read_index(
        &self,
        url: Option<&str>,
        mirror: bool,
    ) -> StoreResult<(PluginIndex, String)> {
        self.ensure_open()?;
        let original = index::url(url.unwrap_or(&self.0.default_index))?;
        let origin = original.to_string();
        let request_url = index::apply_mirror(original, mirror)?;
        let response = self
            .0
            .outbound
            .execute(
                Request::new(Method::GET, request_url),
                RequestOptions {
                    max_body_bytes: Some(INDEX_MAX_BYTES),
                    total_timeout: Some(INDEX_TIMEOUT),
                    ..Default::default()
                },
            )
            .await?;
        if !response.status.is_success() {
            return Err(StoreError::Upstream("插件索引下载返回非成功状态"));
        }
        let body = response.body.collect().await.map_err(OutboundError::from)?;
        Ok((index::parse(&body)?, origin))
    }

    pub(crate) async fn install_index(&self, request: IndexInstall) -> StoreResult<PluginRecord> {
        let permit = self.admit().await?;
        let (index, index_url) = self
            .read_index(request.index_url.as_deref(), request.mirror)
            .await?;
        let plugin = index
            .plugins
            .iter()
            .find(|plugin| plugin.id == request.id)
            .ok_or(StoreError::NotFound("索引中不存在该插件"))?;
        let version = plugin
            .versions
            .iter()
            .find(|version| {
                version.version == request.version && version.protocol == PROTOCOL_VERSION
            })
            .ok_or(StoreError::Invalid("索引中不存在所选的协议兼容版本".into()))?;
        let downloaded = self
            .download(
                &version.url,
                Some((&version.sha256, version.size)),
                request.mirror,
            )
            .await?;
        let package = self.unpack(downloaded).await?;
        verify_identity(&package.manifest, &plugin.id, plugin.kind, &version.version)?;
        self.commit(
            package,
            Origin {
                kind: "index",
                url: Some(index_url),
            },
            request.upgrade,
            None,
            permit,
        )
        .await
    }

    pub(crate) async fn preview_url(
        &self,
        owner: i64,
        url: &str,
        upgrade: bool,
        mirror: bool,
    ) -> StoreResult<Preview> {
        let permit = self.admit().await?;
        let origin_url = index::url(url)?.to_string();
        let downloaded = self.download(&origin_url, None, mirror).await?;
        let package = self.unpack(downloaded).await?;
        self.stage(
            owner,
            package,
            Origin {
                kind: "url",
                url: Some(origin_url),
            },
            upgrade,
            permit,
        )
        .await
    }

    pub(crate) async fn preview_upload(
        &self,
        owner: i64,
        upgrade: bool,
        body: Body,
    ) -> StoreResult<Preview> {
        let permit = self.admit().await?;
        let downloaded = self.receive_upload(body).await?;
        let package = self.unpack(downloaded).await?;
        self.stage(
            owner,
            package,
            Origin {
                kind: "upload",
                url: None,
            },
            upgrade,
            permit,
        )
        .await
    }

    async fn unpack(&self, downloaded: tempfile::NamedTempFile) -> StoreResult<Package> {
        let staging = self.0.staging_dir.clone();
        tokio::task::spawn_blocking(move || archive::unpack(downloaded.path(), &staging))
            .await
            .map_err(|error| StoreError::Internal(error.into()))?
    }

    async fn stage(
        &self,
        owner: i64,
        package: Package,
        origin: Origin,
        upgrade: bool,
        permit: OwnedSemaphorePermit,
    ) -> StoreResult<Preview> {
        let _guard = self.lock_plugin(&package.manifest.id).await?;
        self.ensure_open()?;
        let previous = self.current(&package.manifest, upgrade).await?;
        let record = self.installed_record(&package.manifest, &origin, previous.as_ref());
        self.0
            .supervisor
            .check_install(&record, &package.manifest)
            .map_err(|_| StoreError::Conflict("插件挂载、平台或保留设置与新清单冲突".into()))?;
        let token = random_token(32);
        let info = PackageInfo {
            id: package.manifest.id.clone(),
            name: package.manifest.name.clone(),
            version: package.manifest.version.clone(),
            kind: package.manifest.kind,
            protocol: package.manifest.protocol,
            description: package.manifest.description.clone(),
            origin: origin.kind,
            origin_url: origin.url.clone(),
            upgrade,
            previous_version: previous.as_ref().map(|record| record.version.clone()),
            unpacked_bytes: package.unpacked_bytes,
        };
        let expires = Instant::now() + STAGING_TTL;
        let expires_at = now_ms() + STAGING_TTL.as_millis() as i64;
        self.0.staging.lock().await.insert(
            token.clone(),
            Staged {
                owner,
                expires,
                package,
                origin,
                upgrade,
                previous,
                permit,
            },
        );
        Ok(Preview {
            confirm_token: token,
            expires_at,
            plugin: info,
        })
    }

    pub(crate) async fn confirm(&self, owner: i64, token: &str) -> StoreResult<PluginRecord> {
        self.ensure_open()?;
        let staged = self.take_stage(owner, token).await?;
        // 令牌在事务前消费；失败也不能重放。变更事务独立于 HTTP future，断开不留下半升级。
        self.commit(
            staged.package,
            staged.origin,
            staged.upgrade,
            Some(staged.previous),
            staged.permit,
        )
        .await
    }

    pub(crate) async fn cancel(&self, owner: i64, token: &str) -> StoreResult<()> {
        let staged = self.take_stage(owner, token).await?;
        discard(vec![staged]).await
    }

    async fn take_stage(&self, owner: i64, token: &str) -> StoreResult<Staged> {
        let mut stages = self.0.staging.lock().await;
        let stage = stages
            .get(token)
            .filter(|stage| stage.owner == owner)
            .ok_or(StoreError::NotFound(
                "暂存令牌不存在、已消费或不属于当前管理员",
            ))?;
        let expired = stage.expires <= Instant::now();
        let stage = stages.remove(token).unwrap();
        drop(stages);
        if expired {
            discard(vec![stage]).await?;
            return Err(StoreError::NotFound("暂存令牌已过期，请重新预检"));
        }
        Ok(stage)
    }

    async fn admit(&self) -> StoreResult<OwnedSemaphorePermit> {
        self.ensure_open()?;
        self.cleanup_expired().await?;
        self.0
            .capacity
            .clone()
            .try_acquire_owned()
            .map_err(|_| StoreError::Busy)
    }

    async fn cleanup_expired(&self) -> StoreResult<()> {
        let mut stages = self.0.staging.lock().await;
        let expired: Vec<_> = stages
            .iter()
            .filter(|(_, stage)| stage.expires <= Instant::now())
            .map(|(token, _)| token.clone())
            .collect();
        let expired = expired
            .into_iter()
            .filter_map(|token| stages.remove(&token))
            .collect();
        drop(stages);
        discard(expired).await
    }

    pub(crate) fn ensure_open(&self) -> StoreResult<()> {
        if self.0.stop.is_cancelled() {
            Err(StoreError::Closed)
        } else {
            Ok(())
        }
    }

    pub(crate) fn request_stop(&self) {
        self.0.stop.cancel();
        self.0.tasks.close();
    }
    pub(crate) async fn shutdown(&self) {
        self.request_stop();
        self.0.tasks.wait().await;
        let stages = std::mem::take(&mut *self.0.staging.lock().await)
            .into_values()
            .collect();
        if let Err(error) = discard(stages).await {
            tracing::warn!(%error, "退出时清理插件暂存失败");
        }
    }

    pub(super) fn installed_directory(&self, record: &PluginRecord) -> PathBuf {
        self.0.root.join(record.kind.directory()).join(&record.id)
    }

    /// 无运行槽位的损坏/故障安装仍可在管理页显示清单并卸载，不触发加载或执行。
    pub(crate) async fn disk_manifest(
        &self,
        record: &PluginRecord,
    ) -> StoreResult<Option<Manifest>> {
        let path = self.installed_directory(record).join("plugin.json");
        if !tokio::fs::symlink_metadata(&path)
            .await
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() <= 1024 * 1024)
        {
            return Ok(None);
        }
        let bytes = tokio::fs::read(path).await?;
        let manifest: Manifest = match serde_json::from_slice(&bytes) {
            Ok(manifest) => manifest,
            Err(_) => return Ok(None),
        };
        if manifest.validate().is_err()
            || manifest.id != record.id
            || manifest.kind != record.kind
            || manifest.version != record.version
        {
            return Ok(None);
        }
        Ok(Some(manifest))
    }
}

async fn discard(stages: Vec<Staged>) -> StoreResult<()> {
    if stages.is_empty() {
        return Ok(());
    }
    tokio::task::spawn_blocking(move || {
        for stage in stages {
            stage.package.directory.close()?;
        }
        Ok(())
    })
    .await
    .map_err(|error| StoreError::Internal(error.into()))?
}

fn verify_identity(
    manifest: &Manifest,
    id: &str,
    kind: PluginKind,
    version: &str,
) -> StoreResult<()> {
    if manifest.id != id || manifest.kind != kind || manifest.version != version {
        Err(StoreError::Invalid(
            "包内清单的 id/kind/version 与索引声明不一致".into(),
        ))
    } else {
        Ok(())
    }
}

fn same_record(left: Option<&PluginRecord>, right: Option<&PluginRecord>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => {
            left.id == right.id
                && left.kind == right.kind
                && left.version == right.version
                && left.enabled == right.enabled
                && left.segment == right.segment
                && left.root_mount == right.root_mount
                && left.settings == right.settings
                && left.origin == right.origin
                && left.origin_url == right.origin_url
                && left.installed_at == right.installed_at
                && left.updated_at == right.updated_at
        }
        _ => false,
    }
}
