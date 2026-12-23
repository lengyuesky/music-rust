//! 宿主曲库：平台插件只负责元数据，缓存、合并、落库、回落和准入全部在这里。

mod admission;
mod backend;
mod boards;
mod cache;
mod cover;
mod directory;
pub(crate) mod http;
pub(crate) mod ids;
mod lyrics;
mod matching;
mod search;
mod settings;

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::{cross_catalog, songlist_catalog};

#[cfg(test)]
use std::sync::atomic::Ordering;
use std::{
    fmt,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, AtomicU64},
    },
    time::Duration,
};

use ::http::HeaderMap;
use async_trait::async_trait;
use lxsc_proto::{
    ErrorCode, Lyrics, Page, PlatformCapability, PlatformSpec, PluginError, Track,
    platform::TrackRequest,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::{
    db::{Db, PreparedTracks},
    plugins::{client::CallError, supervisor::Supervisor},
    settings::SettingsService,
};

use admission::Gate;
use backend::{Operation, Platforms, PluginPlatforms, normalize_response};
use cache::{Fetched, Policy, RequestCache};

pub(crate) use cover::ResolvedCover;
pub(crate) use search::SearchKind;
pub(crate) use settings::{CatalogSettings, CatalogSettingsValues};

pub(crate) type CatalogResult<T> = Result<T, CatalogError>;

#[derive(Debug, Clone)]
pub(crate) enum CatalogError {
    Protocol { error: PluginError, cache: bool },
    MissingTracks(Vec<String>),
}

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Protocol { error, .. } => error.fmt(f),
            Self::MissingTracks(ids) => write!(f, "找不到 {} 首待保存曲目的元数据", ids.len()),
        }
    }
}
impl std::error::Error for CatalogError {}

impl CatalogError {
    pub(crate) fn new(code: ErrorCode, message: &'static str) -> Self {
        let cache = !matches!(
            code,
            ErrorCode::Timeout | ErrorCode::Busy | ErrorCode::Unavailable
        );
        Self::Protocol {
            error: PluginError::new(code, message),
            cache,
        }
    }
    pub(crate) fn bad_request(message: &'static str) -> Self {
        Self::new(ErrorCode::BadRequest, message)
    }
    pub(crate) fn not_found(message: &'static str) -> Self {
        Self::new(ErrorCode::NotFound, message)
    }
    pub(crate) fn unsupported() -> Self {
        Self::new(ErrorCode::Unsupported, "平台没有声明此能力")
    }
    pub(crate) fn unavailable(message: &'static str) -> Self {
        Self::new(ErrorCode::Unavailable, message)
    }
    pub(crate) fn upstream(message: &'static str) -> Self {
        Self::new(ErrorCode::Upstream, message)
    }
    pub(crate) fn internal(message: &'static str) -> Self {
        Self::Protocol {
            error: PluginError::new(ErrorCode::Internal, message),
            cache: false,
        }
    }
    pub(crate) fn timeout() -> Self {
        Self::new(ErrorCode::Timeout, "曲库上游调用超过截止时间")
    }
    pub(crate) fn busy() -> Self {
        let mut error = PluginError::new(ErrorCode::Busy, "曲库请求过多，请稍后重试");
        error.retry_after_ms = Some(2000);
        Self::Protocol {
            error,
            cache: false,
        }
    }
    pub(crate) fn cancelled() -> Self {
        Self::unavailable("曲库正在退出，请稍后重试")
    }
    pub(crate) fn database(error: anyhow::Error) -> Self {
        tracing::error!(%error, "曲库数据库操作失败");
        Self::internal("曲库数据库操作失败")
    }
    pub(crate) fn platform(error: CallError) -> Self {
        if matches!(&error, CallError::Remote { error, .. } if error.code == ErrorCode::NotFound) {
            tracing::debug!(%error, "平台插件调用失败");
        } else {
            tracing::warn!(%error, "平台插件调用失败");
        }
        match error {
            CallError::Timeout => Self::timeout(),
            CallError::Unsupported => Self::unsupported(),
            CallError::Remote { mut error, .. } => {
                if matches!(error.code, ErrorCode::Unknown(_)) {
                    error.code = ErrorCode::Internal;
                }
                // 保留机器错误码与重试时长，不回显不受信任的平台正文或内部地址。
                error.message = "平台未能返回请求的元数据".into();
                error.reason = None;
                let cache = !matches!(error.code, ErrorCode::Timeout | ErrorCode::Busy);
                Self::Protocol { error, cache }
            }
            CallError::InvalidHandle | CallError::InvalidResponse(_) => {
                Self::upstream("平台响应不符合协议")
            }
            CallError::Transport(_) => Self::upstream("无法与平台插件通信"),
        }
    }
    pub(crate) fn protocol(&self) -> PluginError {
        match self {
            Self::Protocol { error, .. } => error.clone(),
            Self::MissingTracks(_) => PluginError::new(
                ErrorCode::NotFound,
                "部分曲目元数据不存在或已超过一小时窗口，请先重新搜索",
            ),
        }
    }
    pub(crate) fn cacheable_failure(&self) -> bool {
        matches!(self, Self::Protocol { cache: true, .. })
    }
    /// H5 可精确向用户指出哪几个 ID 没有元数据，预检失败时不会写入任何曲目。
    #[allow(dead_code, reason = "资料库写路径 H5 在下一轮接入")]
    pub(crate) fn missing_ids(&self) -> Option<&[String]> {
        match self {
            Self::MissingTracks(ids) => Some(ids),
            _ => None,
        }
    }
}

pub(crate) trait Clock: Send + Sync {
    fn now_ms(&self) -> i64;

    /// 生产使用单调时钟；领域测试可注入推进信号，无须真实等待宽限期。
    fn sleep(&self, duration: Duration) -> futures_util::future::BoxFuture<'static, ()> {
        Box::pin(tokio::time::sleep(duration))
    }
}
struct SystemClock;
impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        crate::db::now_ms()
    }
}

/// H4 的音源实例管理只需提供这两个可选动作；它负责仅选择声明了动作的实例。
/// 输入永远带宿主 id 与原样 extra，调用方在此施加各 8 秒上限。
#[async_trait]
pub(crate) trait SourceMetadata: Send + Sync {
    /// 音源实例或凭据更新时改变此值，隔离歌词成功缓存与在途请求。
    fn cache_key(&self) -> String {
        String::new()
    }
    async fn lyric(&self, _track: &Track) -> Result<Option<Lyrics>, PluginError> {
        Ok(None)
    }
    async fn pic(&self, _track: &Track) -> Result<Option<String>, PluginError> {
        Ok(None)
    }
}
#[cfg(test)]
struct NoSourceMetadata;
#[cfg(test)]
#[async_trait]
impl SourceMetadata for NoSourceMetadata {}

/// 自定义接口的出站回落接缝。生产实现按运行时私网策略校验 DNS/连接/重定向。
/// get 与 get_scoped 均包含响应体读取，总时限 5 秒、正文最多 256 KiB；取消 future 即中断连接。
#[async_trait]
pub(crate) trait MetadataHttp: Send + Sync {
    async fn get(
        &self,
        url: &str,
        headers: HeaderMap,
    ) -> Result<Option<MetadataHttpResponse>, PluginError>;

    /// 生产实现中 false 固定仅公网，true 仍受实时设置约束；默认转调 get 兼容现有测试出口。
    async fn get_scoped(
        &self,
        url: &str,
        headers: HeaderMap,
        _allow_private: bool,
    ) -> Result<Option<MetadataHttpResponse>, PluginError> {
        self.get(url, headers).await
    }
}
#[derive(Debug, Clone)]
pub(crate) struct MetadataHttpResponse {
    pub(crate) status: u16,
    pub(crate) content_type: Option<String>,
    pub(crate) body: Vec<u8>,
}
#[cfg(test)]
struct NoMetadataHttp;
#[cfg(test)]
#[async_trait]
impl MetadataHttp for NoMetadataHttp {
    async fn get(
        &self,
        _url: &str,
        _headers: HeaderMap,
    ) -> Result<Option<MetadataHttpResponse>, PluginError> {
        Ok(None)
    }
}

#[derive(Clone)]
pub(crate) struct Catalog(Arc<Services>);

struct Services {
    db: Db,
    platforms: Arc<dyn Platforms>,
    settings: Arc<dyn CatalogSettings>,
    clock: Arc<dyn Clock>,
    source: RwLock<Arc<dyn SourceMetadata>>,
    metadata_http: RwLock<Arc<dyn MetadataHttp>>,
    source_generation: AtomicU64,
    http_generation: AtomicU64,
    cache: RequestCache<Value>,
    foreground: Gate,
    work: Gate,
    custom: Gate,
    board_background: Gate,
    search_background: Arc<tokio::sync::Semaphore>,
    warm: std::sync::Mutex<boards::WarmState>,
    started: AtomicBool,
    shutdown: CancellationToken,
    tasks: TaskTracker,
}

impl Catalog {
    /// 生产装配必须显式提供强类型设置和安全出站，不存在空的自定义歌词出口。
    pub(crate) fn new(
        db: Db,
        supervisor: Supervisor,
        settings: SettingsService,
        metadata_http: Arc<dyn MetadataHttp>,
        source: Arc<dyn SourceMetadata>,
    ) -> Self {
        Self::assemble(
            db,
            Arc::new(PluginPlatforms(supervisor)),
            Arc::new(settings),
            Arc::new(SystemClock),
            metadata_http,
            source,
            // 生产以前在构造后注入一次 Sources，代次因此为 1；保持为 1，
            // 确保这次重构后已持久化的歌词和封面缓存键仍然有效。
            1,
        )
    }

    fn assemble(
        db: Db,
        platforms: Arc<dyn Platforms>,
        settings: Arc<dyn CatalogSettings>,
        clock: Arc<dyn Clock>,
        metadata_http: Arc<dyn MetadataHttp>,
        source: Arc<dyn SourceMetadata>,
        source_generation: u64,
    ) -> Self {
        let shutdown = CancellationToken::new();
        let tasks = TaskTracker::new();
        Self(Arc::new(Services {
            db,
            platforms,
            settings,
            clock: clock.clone(),
            source: RwLock::new(source),
            metadata_http: RwLock::new(metadata_http),
            source_generation: AtomicU64::new(source_generation),
            http_generation: AtomicU64::new(0),
            cache: RequestCache::new(1500, clock, shutdown.clone(), tasks.clone()),
            foreground: Gate::new(16, 32),
            work: Gate::new(32, 64),
            custom: Gate::new(8, 16),
            board_background: Gate::new(3, 32),
            search_background: Arc::new(tokio::sync::Semaphore::new(
                search::MAX_BACKGROUND_SEARCHES,
            )),
            warm: std::sync::Mutex::new(boards::WarmState::default()),
            started: AtomicBool::new(false),
            shutdown,
            tasks,
        }))
    }

    /// 测试替换可控音源；生产实例在构造时直接注入真实 Sources。
    #[cfg(test)]
    pub(crate) fn set_source_metadata(&self, source: Arc<dyn SourceMetadata>) {
        let mut current = self.0.source.write().unwrap();
        *current = source;
        self.0.source_generation.fetch_add(1, Ordering::AcqRel);
    }

    /// 领域单元测试替换可控出口；生产入口在构造时注入 H7 的真实客户端。
    #[cfg(test)]
    pub(crate) fn set_metadata_http(&self, http: Arc<dyn MetadataHttp>) {
        let mut current = self.0.metadata_http.write().unwrap();
        *current = http;
        self.0.http_generation.fetch_add(1, Ordering::AcqRel);
    }

    /// 一次操作的只读设置投影，配置标记与数值来自同一份 H1 快照。
    pub(crate) async fn settings(&self) -> CatalogResult<CatalogSettingsValues> {
        self.0.settings.snapshot().await
    }

    pub(crate) async fn search_platforms(&self) -> CatalogResult<Vec<PlatformSpec>> {
        let ready = self.0.platforms.ready();
        let selected = self.settings().await?.search_platforms(&ready);
        Ok(selected
            .into_iter()
            .filter_map(|id| ready.iter().find(|platform| platform.id == id).cloned())
            .collect())
    }

    fn supports(&self, platform: &str, capability: PlatformCapability) -> bool {
        self.0
            .platforms
            .ready()
            .iter()
            .any(|spec| spec.id == platform && spec.capabilities.contains(&capability))
    }

    async fn call<Q: Serialize, R: DeserializeOwned>(
        &self,
        platform: &str,
        operation: Operation,
        input: &Q,
        ttl: Duration,
    ) -> CatalogResult<R> {
        let ready = self.0.platforms.ready();
        let Some(spec) = ready.iter().find(|spec| spec.id == platform) else {
            return Err(CatalogError::unavailable("平台插件暂未就绪"));
        };
        if !spec.capabilities.contains(&operation.capability()) {
            return Err(CatalogError::unsupported());
        }
        let input = serde_json::to_value(input)
            .map_err(|_| CatalogError::internal("平台请求序列化失败"))?;
        // 缓存有效期设置是键的一部分；旧配置的迟到请求不能写进新配置的命名空间。
        let key = format!(
            "platform/{platform}/{}/{}:{}",
            operation.key(),
            ttl.as_secs(),
            serde_json::to_string(&input)
                .map_err(|_| CatalogError::internal("平台缓存键构造失败"))?
        );
        let catalog = self.clone();
        let platform = platform.to_owned();
        let value = self
            .0
            .cache
            .load(
                key,
                Policy {
                    ttl,
                    failures: true,
                    keep_alive: false,
                    deadline: operation.deadline(),
                },
                move || async move {
                    let _work = catalog.0.work.acquire().await?;
                    let output = catalog
                        .0
                        .platforms
                        .call(&platform, operation, input.clone())
                        .await?;
                    let value = normalize_response(&platform, operation, &input, output)?;
                    let cache = !matches!(
                        operation,
                        Operation::SearchTracks
                            | Operation::SearchArtists
                            | Operation::SearchAlbums
                    ) || value["items"]
                        .as_array()
                        .is_some_and(|items| !items.is_empty());
                    Ok(Fetched { value, cache })
                },
            )
            .await?;
        serde_json::from_value(value)
            .map_err(|_| CatalogError::internal("曲库缓存数据不符合接口类型"))
    }

    async fn remember(&self, tracks: &[Track]) -> CatalogResult<()> {
        self.0
            .db
            .cache_catalog_tracks(tracks.to_vec(), self.0.clock.now_ms())
            .await
            .map_err(CatalogError::database)
    }

    /// 按宿主 ID 读取；local_only=true 只读临时缓存与长期曲目，否则最后调用对应平台 track。
    /// 内部结果包含 extra；只在协议输出边界去掉它。
    pub(crate) async fn track(&self, id: &str, local_only: bool) -> CatalogResult<Track> {
        let parsed = ids::parse_track_id(id)?;
        let mut cached = self
            .0
            .db
            .catalog_tracks_at(vec![id.to_owned()], self.0.clock.now_ms())
            .await
            .map_err(CatalogError::database)?;
        let track = if let Some(track) = cached.pop() {
            track
        } else {
            if local_only {
                return Err(CatalogError::not_found("本地曲目元数据不存在"));
            }
            self.call(
                parsed.platform,
                Operation::Track,
                &TrackRequest {
                    key: parsed.key.into(),
                },
                Duration::from_secs(1800),
            )
            .await?
        };
        self.remember(std::slice::from_ref(&track)).await?;
        Ok(track)
    }

    /// 保序、保留重复、缺失跳过；格式错误的 ID 报 bad_request，绝不访问平台。
    pub(crate) async fn tracks(&self, ids: &[String]) -> CatalogResult<Vec<Track>> {
        check_ids(ids)?;
        let tracks = self
            .0
            .db
            .catalog_tracks_at(ids.to_vec(), self.0.clock.now_ms())
            .await
            .map_err(CatalogError::database)?;
        self.remember(&tracks).await?;
        Ok(tracks)
    }

    /// H5 写事务的预检：只读本地，一次报告全部缺失 ID，保留完整元数据直到外层事务执行。
    #[allow(dead_code, reason = "资料库写路径 H5 在下一轮接入")]
    pub(crate) async fn prepare_tracks(&self, ids: &[String]) -> CatalogResult<PreparedTracks> {
        check_ids(ids)?;
        let tracks = self
            .0
            .db
            .catalog_tracks_at(ids.to_vec(), self.0.clock.now_ms())
            .await
            .map_err(CatalogError::database)?;
        let present = tracks
            .iter()
            .map(Track::host_id)
            .collect::<std::collections::HashSet<_>>();
        let mut missing = Vec::new();
        for id in ids {
            if !present.contains(id) && !missing.contains(id) {
                missing.push(id.clone());
            }
        }
        if !missing.is_empty() {
            return Err(CatalogError::MissingTracks(missing));
        }
        Ok(PreparedTracks {
            items: tracks,
            at: self.0.clock.now_ms(),
        })
    }

    /// 不需要组合写事务时的便捷落库入口；失败不部分保存。
    #[allow(dead_code, reason = "资料库和播放的长期保存 H4/H5 在下一轮接入")]
    pub(crate) async fn ensure_tracks(&self, ids: &[String]) -> CatalogResult<Vec<Track>> {
        let prepared = self.prepare_tracks(ids).await?;
        self.0
            .db
            .main_write_tx(move |tx| {
                prepared.persist_in(tx)?;
                Ok(prepared.items)
            })
            .await
            .map_err(CatalogError::database)
    }

    /// H5 的 /library/search 使用；只搜长期曲目，不调用平台。
    #[allow(dead_code, reason = "资料库本地搜索 H5 在下一轮接入")]
    pub(crate) async fn local_search(
        &self,
        query: &str,
        limit: u32,
        offset: u64,
    ) -> CatalogResult<Page<Track>> {
        check_local_search(query, limit, offset)?;
        let result = self
            .0
            .db
            .search_tracks(query, limit, offset)
            .await
            .map_err(CatalogError::database)?;
        self.remember(&result.items).await?;
        Ok(result)
    }

    /// H5 资料库的用户可读集合搜索；在 SQL 中先过滤 ID，避免分页后才过滤造成数量与页码错误。
    #[allow(dead_code, reason = "资料库用户可读 ID 集合由 H5 在下一轮提供")]
    pub(crate) async fn local_search_in(
        &self,
        ids: &[String],
        query: &str,
        limit: u32,
        offset: u64,
    ) -> CatalogResult<Page<Track>> {
        if ids.len() > 100_000 {
            return Err(CatalogError::new(
                ErrorCode::LimitExceeded,
                "本地搜索集合最多十万首曲目",
            ));
        }
        for id in ids {
            ids::parse_track_id(id)?;
        }
        check_local_search(query, limit, offset)?;
        let result = self
            .0
            .db
            .search_tracks_in(ids, query, limit, offset)
            .await
            .map_err(CatalogError::database)?;
        self.remember(&result.items).await?;
        Ok(result)
    }

    pub(crate) async fn local_search_in_fast(
        &self,
        ids: &[String],
        query: &str,
        limit: u32,
        offset: u64,
        include_total: bool,
    ) -> CatalogResult<Page<Track>> {
        if ids.len() > 100_000 {
            return Err(CatalogError::new(
                ErrorCode::LimitExceeded,
                "本地搜索集合最多十万首曲目",
            ));
        }
        for id in ids {
            ids::parse_track_id(id)?;
        }
        check_local_search(query, limit, offset)?;
        let result = self
            .0
            .db
            .search_tracks_in_fast(ids, query, limit, offset, include_total)
            .await
            .map_err(CatalogError::database)?;
        self.remember(&result.items).await?;
        Ok(result)
    }

    pub(crate) fn stop(&self) {
        self.0.shutdown.cancel();
    }
    pub(crate) async fn shutdown(&self) {
        self.stop();
        self.0.tasks.close();
        self.0.tasks.wait().await;
    }
}

fn check_local_search(query: &str, limit: u32, offset: u64) -> CatalogResult<()> {
    if limit > 1000 || offset > i64::MAX as u64 || query.len() > 1024 || query.contains('\0') {
        return Err(CatalogError::bad_request("本地搜索参数无效"));
    }
    Ok(())
}

fn check_ids(ids: &[String]) -> CatalogResult<()> {
    if ids.len() > 10_000 {
        return Err(CatalogError::new(
            ErrorCode::LimitExceeded,
            "一次最多读取一万首曲目",
        ));
    }
    for id in ids {
        ids::parse_track_id(id)?;
    }
    Ok(())
}

pub(crate) fn public_tracks(tracks: Vec<Track>) -> Vec<Track> {
    tracks.into_iter().map(Track::without_extra).collect()
}
