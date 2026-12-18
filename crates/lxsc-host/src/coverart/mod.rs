//! 封面领域：运行时出站策略、内容校验、纯 Rust 缩放、磁盘缓存、合并抓取与票据。
//!
//! 外部入口先调用 resolve_target 重新鉴权，再调用 CoverService::image；找不到或抓取失败
//! 返回本地占位图。prepare 只检查权限并签发 30 秒票据，consume_ticket 负责插件绑定和一次性。
//! H3 接缝位于 resolve::resolve_remote_urls，返回首选与已展开的自定义回落地址；本模块不展开模板。
//! 自定义回落可返回一层图片 URL 引用，所有引用及重定向继续经过同一个出站地址策略。

mod cache;
mod image;
pub(crate) mod resolve;
mod tickets;
mod work;

#[cfg(test)]
pub(crate) mod tests;

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use lxsc_outbound::Bytes;
use lxsc_proto::{ErrorCode, host::CoverPrepareRequest};
use reqwest::{Method, Request, StatusCode, Url, header};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::{
    config::Config,
    db::Db,
    outbound::{OutboundClient, OutboundError, RequestOptions},
};

pub(crate) use image::{CoverImage, ImageOrigin, normalize_size, placeholder};
pub(crate) use resolve::{RemoteCoverUrls, ResolvedCover, resolve_target};

use cache::DiskCache;
use image::{MAX_COVER_BYTES, board_bytes, digest, from_timestamp_ms, prepare_image};
use tickets::TicketStore;
use work::{OPERATION_TIMEOUT, SharedWork};

pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(9);

#[derive(Debug, thiserror::Error)]
pub(crate) enum CoverError {
    #[error("{0}")]
    BadRequest(&'static str),
    #[error("无权读取此歌单的封面")]
    Forbidden,
    #[error("用户、歌单或上传封面不存在或不可读取")]
    NotFound,
    #[error("封面票据无效或已过期")]
    InvalidTicket,
    #[error("封面服务繁忙")]
    Busy,
    #[error("封面数据库操作失败")]
    Database(#[source] anyhow::Error),
}

impl CoverError {
    pub(crate) fn code(&self) -> ErrorCode {
        match self {
            Self::BadRequest(_) | Self::InvalidTicket => ErrorCode::BadRequest,
            Self::Forbidden => ErrorCode::Forbidden,
            Self::NotFound => ErrorCode::NotFound,
            Self::Busy => ErrorCode::Busy,
            Self::Database(_) => ErrorCode::Internal,
        }
    }
    pub(crate) fn message(&self) -> &'static str {
        match self {
            Self::BadRequest(message) => message,
            Self::Forbidden => "无权读取此歌单的封面",
            Self::NotFound => "用户、歌单或上传封面不存在或不可读取",
            Self::InvalidTicket => "封面票据无效或已过期",
            Self::Busy => "封面服务繁忙",
            Self::Database(_) => "封面数据库操作失败",
        }
    }
}

/// 失败结论只保存固定类别，不保存签名 URL、证书内容或上游自由文本。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CoverFailure {
    UnsafeTarget,
    Timeout,
    Busy,
    InvalidImage,
    Upstream,
    Cache,
}

impl CoverFailure {
    fn cacheable(self) -> bool {
        !matches!(self, Self::Timeout | Self::Busy)
    }
    fn safe_for_stale(self) -> bool {
        self != Self::UnsafeTarget
    }
}

impl From<OutboundError> for CoverFailure {
    fn from(error: OutboundError) -> Self {
        match error {
            OutboundError::Network(
                lxsc_outbound::Error::PrivateAddress
                | lxsc_outbound::Error::InvalidRequest(_)
                | lxsc_outbound::Error::Redirect(_),
            ) => Self::UnsafeTarget,
            OutboundError::Network(lxsc_outbound::Error::Timeout(_)) => Self::Timeout,
            _ => Self::Upstream,
        }
    }
}

#[derive(Clone)]
pub(crate) struct CoverService {
    inner: Arc<Services>,
}
struct Services {
    db: Db,
    outbound: OutboundClient,
    cache: DiskCache,
    work: SharedWork,
    tickets: TicketStore,
    delivery: Arc<Semaphore>,
    decode: Arc<Semaphore>,
}

impl CoverService {
    pub(crate) fn new(config: &Config, db: Db, outbound: OutboundClient) -> Self {
        Self {
            inner: Arc::new(Services {
                db,
                outbound,
                cache: DiskCache::new(config.data_dir.join("covers")),
                work: SharedWork::new(),
                tickets: TicketStore::default(),
                delivery: Arc::new(Semaphore::new(16)),
                decode: Arc::new(Semaphore::new(8)),
            }),
        }
    }

    pub(crate) async fn prepare(
        &self,
        plugin_id: &str,
        mut request: CoverPrepareRequest,
    ) -> Result<String, CoverError> {
        resolve::authorize_target(&self.inner.db, request.user_id, &request.target).await?;
        request.size = normalize_size(request.size);
        self.inner.tickets.issue(plugin_id, request)
    }

    pub(crate) fn consume_ticket(
        &self,
        plugin_id: &str,
        ticket: &str,
    ) -> Result<CoverPrepareRequest, CoverError> {
        self.inner.tickets.consume(plugin_id, ticket)
    }

    /// 与 Go 版相同，慢客户端持有真实图片的交付额度为 16；无排队，繁忙时交付占位图。
    pub(crate) fn acquire_delivery(&self) -> Result<OwnedSemaphorePermit, CoverError> {
        self.inner
            .delivery
            .clone()
            .try_acquire_owned()
            .map_err(|_| CoverError::Busy)
    }

    pub(crate) async fn image(
        &self,
        user_id: i64,
        source: ResolvedCover,
        size: Option<u32>,
    ) -> CoverImage {
        let size = normalize_size(size);
        match source {
            ResolvedCover::Missing => placeholder(size),
            ResolvedCover::Board => {
                self.local_image(user_id, board_bytes(), ImageOrigin::Board, size, None, None)
                    .await
            }
            ResolvedCover::Uploaded(cover) => {
                self.local_image(
                    user_id,
                    cover.data.into(),
                    ImageOrigin::Uploaded,
                    size,
                    u64::try_from(cover.created_at)
                        .ok()
                        .and_then(from_timestamp_ms),
                    Some(cover.id),
                )
                .await
            }
            ResolvedCover::Remote(urls) => self.remote_image(user_id, urls, size).await,
        }
    }

    async fn decode_image(
        &self,
        bytes: Bytes,
        origin: ImageOrigin,
        size: Option<u32>,
        modified: Option<std::time::SystemTime>,
        uploaded_id: Option<String>,
    ) -> Result<CoverImage, CoverFailure> {
        let permit = self
            .inner
            .decode
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| CoverFailure::Busy)?;
        tokio::task::spawn_blocking(move || {
            // spawn_blocking 无法在开始后中断，额度必须由真正的解码任务持有到结束。
            let _permit = permit;
            prepare_image(bytes, origin, size, modified, uploaded_id)
        })
        .await
        .map_err(|_| CoverFailure::InvalidImage)?
    }

    async fn local_image(
        &self,
        user: i64,
        bytes: Bytes,
        origin: ImageOrigin,
        size: Option<u32>,
        modified: Option<std::time::SystemTime>,
        uploaded_id: Option<String>,
    ) -> CoverImage {
        let key = digest(
            format!(
                "local\0{origin:?}\0{}\0{}\0{}",
                digest(&bytes),
                size.unwrap_or(0),
                uploaded_id.as_deref().unwrap_or("")
            )
            .as_bytes(),
        );
        let service = self.clone();
        self.inner
            .work
            .load(user, key.clone(), move || async move {
                if let Ok(Some(cached)) = service.inner.cache.get(key.clone()).await
                    && cached.fresh
                {
                    return Ok(cached.image);
                }
                let image = service
                    .decode_image(bytes, origin, size, modified, uploaded_id)
                    .await?;
                let _ = service.inner.cache.put(key, image.clone()).await;
                Ok(image)
            })
            .await
            .unwrap_or_else(|_| placeholder(size))
    }

    async fn remote_image(
        &self,
        user: i64,
        urls: RemoteCoverUrls,
        size: Option<u32>,
    ) -> CoverImage {
        let allow_private = self.inner.outbound.allow_private();
        let scope = if allow_private { "private" } else { "public" };
        if urls.primary.is_none() && urls.fallback.is_none() {
            return placeholder(size);
        }
        let address = urls.primary.as_ref().map(|url| sized_address(url, size));
        let primary_key = address
            .as_ref()
            .map(|url| digest(format!("{scope}\0{url}\0{}", size.unwrap_or(0)).as_bytes()));
        let key = digest(
            format!(
                "{scope}\0{}\0{}\0{}",
                address.as_deref().unwrap_or(""),
                urls.fallback.as_deref().unwrap_or(""),
                size.unwrap_or(0)
            )
            .as_bytes(),
        );
        let service = self.clone();
        let lookup_primary = primary_key.clone();
        let lookup_key = key.clone();
        let started = Instant::now();
        let result = self
            .inner
            .work
            .load(user, key.clone(), move || async move {
                for candidate in lookup_primary.iter().chain(std::iter::once(&lookup_key)) {
                    if let Ok(Some(cached)) = service.inner.cache.get(candidate.clone()).await
                        && cached.fresh
                    {
                        return Ok(cached.image);
                    }
                }
                let mut result = Err(CoverFailure::Upstream);
                if let Some(address) = address {
                    let primary = async {
                        let result = service
                            .fetch(&address, ImageOrigin::Original, size, false, allow_private)
                            .await;
                        if result.as_ref().is_err_and(|error| error.safe_for_stale())
                            && let Some(original) = urls
                                .primary
                                .as_ref()
                                .filter(|original| **original != address)
                        {
                            return service
                                .fetch(original, ImageOrigin::Original, size, false, allow_private)
                                .await;
                        }
                        result
                    };
                    result = if urls.fallback.is_some() {
                        // 排队和缓存读取不能挤掉自定义回落的五秒预算，与 Go 一致。
                        let budget = OPERATION_TIMEOUT
                            .saturating_sub(started.elapsed())
                            .saturating_sub(Duration::from_secs(5))
                            .max(Duration::from_millis(250))
                            .min(Duration::from_secs(3));
                        tokio::time::timeout(budget, primary)
                            .await
                            .unwrap_or(Err(CoverFailure::Timeout))
                    } else {
                        primary.await
                    };
                }
                if result.is_err()
                    && let Some(fallback) = urls.fallback
                {
                    let remaining = OPERATION_TIMEOUT
                        .saturating_sub(started.elapsed())
                        .min(Duration::from_secs(5));
                    result = tokio::time::timeout(
                        remaining,
                        service.fetch(&fallback, ImageOrigin::Custom, size, true, allow_private),
                    )
                    .await
                    .unwrap_or(Err(CoverFailure::Timeout));
                }
                if let Ok(image) = &result {
                    let target = if image.origin == ImageOrigin::Original {
                        lookup_primary.unwrap_or(lookup_key)
                    } else {
                        lookup_key
                    };
                    let _ = service.inner.cache.put(target, image.clone()).await;
                }
                result
            })
            .await;
        match result {
            Ok(image) => image,
            Err(cause) => {
                tracing::debug!(?cause, "封面使用本地兜底");
                if cause.safe_for_stale() {
                    for candidate in primary_key.iter().chain(std::iter::once(&key)) {
                        if let Ok(Some(mut cached)) = self.inner.cache.get(candidate.clone()).await
                        {
                            if !cached.fresh {
                                cached.image.origin = ImageOrigin::Stale;
                            }
                            return cached.image;
                        }
                    }
                }
                placeholder(size)
            }
        }
    }

    async fn fetch(
        &self,
        address: &str,
        origin: ImageOrigin,
        size: Option<u32>,
        reference: bool,
        allow_private: bool,
    ) -> Result<CoverImage, CoverFailure> {
        let mut address = address.to_owned();
        for hop in 0..=usize::from(reference) {
            let url = Url::parse(&address).map_err(|_| CoverFailure::UnsafeTarget)?;
            let mut request = Request::new(Method::GET, url);
            request.headers_mut().insert(
                header::USER_AGENT,
                header::HeaderValue::from_static("Mozilla/5.0"),
            );
            request.headers_mut().insert(
                header::ACCEPT_ENCODING,
                header::HeaderValue::from_static("identity"),
            );
            // 公网作用域固定 public_only；私网作用域仍由 execute 按当前运行时设置校验。
            let response = self
                .inner
                .outbound
                .execute(
                    request,
                    RequestOptions {
                        max_body_bytes: Some(MAX_COVER_BYTES as u64),
                        public_only: !allow_private,
                        http: lxsc_outbound::RequestOptions {
                            max_redirects: 3,
                            ..lxsc_outbound::RequestOptions::default()
                        },
                        ..RequestOptions::default()
                    },
                )
                .await
                .map_err(CoverFailure::from)?;
            if response.status != StatusCode::OK {
                return Err(CoverFailure::Upstream);
            }
            let last_modified = response
                .headers
                .get(header::LAST_MODIFIED)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| httpdate::parse_http_date(value).ok());
            let data = response
                .body
                .collect()
                .await
                .map_err(OutboundError::from)
                .map_err(CoverFailure::from)?;
            let image = self
                .decode_image(data.clone(), origin, size, last_modified, None)
                .await;
            if let Ok(image) = image {
                return Ok(image);
            }
            if hop == 0
                && reference
                && data.len() <= 64 << 10
                && let Some(next) = cover_reference(&data)
            {
                address = next;
            } else {
                return Err(CoverFailure::InvalidImage);
            }
        }
        Err(CoverFailure::InvalidImage)
    }
}

fn sized_address(address: &str, size: Option<u32>) -> String {
    let Some(size) = size else {
        return address.into();
    };
    if let Ok(url) = Url::parse(address)
        && matches!(url.scheme(), "http" | "https")
        && url.query().is_none()
        && url.fragment().is_none()
        && url
            .host_str()
            .is_some_and(|host| host.to_ascii_lowercase().ends_with(".music.126.net"))
    {
        return format!("{address}?imageView&thumbnail={size}x{size}&type=jpg&quality=85");
    }
    address.into()
}

fn cover_reference(data: &[u8]) -> Option<String> {
    fn from_value(value: &serde_json::Value, depth: usize) -> Option<String> {
        if depth > 3 {
            return None;
        }
        if let Some(value) = value.as_str() {
            return Some(value.to_owned());
        }
        for key in ["url", "cover", "coverUrl", "pic", "picUrl", "data"] {
            if let Some(value) = value
                .get(key)
                .and_then(|value| from_value(value, depth + 1))
            {
                return Some(value);
            }
        }
        None
    }
    let text = std::str::from_utf8(data).ok()?.trim();
    if text.starts_with("http://") || text.starts_with("https://") {
        return Some(text.into());
    }
    serde_json::from_slice(data)
        .ok()
        .and_then(|value| from_value(&value, 0))
}
