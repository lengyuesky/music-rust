//! 宿主与插件开发库共用的出站信任边界，不依赖 axum，也不包含 JS。
//!
//! 每一跳独立取连接；新建时在本地解析、筛选目标地址，再只连接这些数字地址。
//! 受限模式下 HTTP CONNECT 与 SOCKS5H 也不能把域名交给代理重新解析。允许
//! 内网时保留开发库原有的远端解析行为。此处不是原生插件的进程级沙箱。
//!
//! 短时复用的安全依据是连接建立时已校验实际 IP，既有 socket 不会触发新的 DNS
//! 解析，不会被 DNS 重绑定改指向其它地址。池按 scheme、目标主机/端口、私网许可
//! 和证书校验策略隔离，代理固定于 Client；自定义 Host 不影响连接与复用键。
//! 只有完整读到响应体结尾且连接仍可用才归还；空闲项 15 秒主动关闭，每键最多 2 条、
//! 全局最多 32 条。Client 的克隆共享池，独立 Client 不共享；全部释放即关闭空闲项。
//!
//! 响应体按需读取，丢弃请求 future 或未完成的响应体会中止连接驱动。总超时、并发
//! 额度由调用方管理；本模块提供连接、响应头、读空闲三个独立期限和可选体上限。

mod pool;
mod transport;

#[cfg(test)]
mod tests;

use std::{
    future::Future,
    io,
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, Weak},
    task::{Context, Poll},
    time::Duration,
};

use futures_util::Stream;
use http_body::{Body, Frame, SizeHint};
use http_body_util::BodyExt;
use hyper::{Request as HttpRequest, body::Incoming, client::conn::http1};
use hyper_util::rt::TokioIo;
use reqwest::{
    Body as RequestBody, Method, Request, StatusCode, Url,
    header::{self, HeaderMap, HeaderValue},
};
use tokio::{net::lookup_host, time::Sleep};
use url::Position;

use pool::{Activity, Connection, ConnectionTask, Key, ObservedIo, Pool, SharedBody};
use transport::{Connector, Target};

pub use transport::is_public;

const MAX_REDIRECTS: usize = 10;

/// 单次请求的兼容选项；不会放宽公网地址与代理校验。
#[derive(Clone, Copy, Debug)]
pub struct RequestOptions {
    /// 仅跳过目标服务器的证书链与名称校验，代理 TLS 仍须校验证书。
    pub insecure: bool,
    pub max_redirects: usize,
    /// 达到上限时返回最后一个跳转响应，兼容 needle 的 follow_max。
    pub return_last_redirect: bool,
    /// 自定义 Host 不改变连接地址或 TLS 名称。
    pub use_request_host: bool,
}

impl Default for RequestOptions {
    fn default() -> Self {
        Self {
            insecure: false,
            max_redirects: MAX_REDIRECTS,
            return_last_redirect: false,
            use_request_host: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TimeoutPhase {
    Connect,
    ResponseHeaders,
    ReadIdle,
    Total,
}

impl std::fmt::Display for TimeoutPhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Connect => "连接",
            Self::ResponseHeaders => "响应头",
            Self::ReadIdle => "读空闲",
            Self::Total => "总时限",
        })
    }
}

/// 连接期限含 DNS、TCP、代理握手和目标 TLS；响应头期限在连接就绪后开始。
/// 读空闲只在等待下一帧时计时，不把调用方的反压或整首音频时长算作超时。
#[derive(Clone, Copy, Debug)]
pub struct Timeouts {
    pub connect: Option<Duration>,
    pub response_headers: Option<Duration>,
    pub read_idle: Option<Duration>,
}

impl Timeouts {
    /// 开发库用自己的单次总超时，保留原有行为。
    pub const fn none() -> Self {
        Self {
            connect: None,
            response_headers: None,
            read_idle: None,
        }
    }
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            connect: Some(Duration::from_secs(5)),
            response_headers: Some(Duration::from_secs(8)),
            read_idle: Some(Duration::from_secs(30)),
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct RequestPolicy {
    pub allow_private: bool,
    /// None 用于音频流；下载索引、插件包和图片须显式指定。
    pub max_body_bytes: Option<u64>,
    /// 可选总期限贯穿全部跳转和读体；音频转发保持 None。
    pub total_timeout: Option<Duration>,
    pub timeouts: Timeouts,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("无效的出站网络配置：{0}")]
    InvalidConfig(&'static str),
    #[error("无效的出站请求：{0}")]
    InvalidRequest(&'static str),
    #[error("出站目标没有获准连接的公网地址")]
    PrivateAddress,
    #[error("出站目标没有可用的地址")]
    NoAddress,
    #[error("出站地址解析失败：{0}")]
    Dns(#[source] io::Error),
    #[error("出站连接失败：{0}")]
    Transport(#[from] io::Error),
    #[error("出站 HTTP 请求失败：{0}")]
    Http(#[from] hyper::Error),
    #[error("出站代理失败：{0}")]
    Proxy(&'static str),
    #[error("出站重定向失败：{0}")]
    Redirect(&'static str),
    #[error("出站{0}超时")]
    Timeout(TimeoutPhase),
    #[error("出站响应体超过 {0} 字节")]
    BodyTooLarge(u64),
}

/// 解析接口供隔离测试注入合成 DNS；生产默认使用本地系统解析器。
/// 返回的地址仍须经过同一份公网分类，无法跳过安全策略。
pub trait Resolver: Send + Sync {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send + 'a>>;
}

struct SystemResolver;

impl Resolver for SystemResolver {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send + 'a>> {
        Box::pin(async move { Ok(lookup_host((host, port)).await?.collect()) })
    }
}

/// 克隆共享解析器、TLS 配置和按安全策略隔离的短时空闲池。
#[derive(Clone)]
pub struct Client {
    connector: Arc<Connector>,
    pool: Arc<Pool>,
}

impl Client {
    pub fn new(proxy: Option<&str>) -> Result<Self, Error> {
        Self::with_resolver(proxy, Arc::new(SystemResolver))
    }

    #[doc(hidden)]
    pub fn with_resolver(proxy: Option<&str>, resolver: Arc<dyn Resolver>) -> Result<Self, Error> {
        Ok(Self {
            connector: Arc::new(Connector::new(proxy, resolver)?),
            pool: Arc::new(Pool::new(pool::Config::default())),
        })
    }

    /// 仅校验目标及本地解析，不建立上游连接。用于交付跳转前检查管理员的策略。
    /// 返回值不是以后跳过解析的凭证；实际请求每跳独立取连接，新建时重新解析和校验。
    pub async fn validate_url(
        &self,
        url: &Url,
        policy: RequestPolicy,
    ) -> Result<Vec<SocketAddr>, Error> {
        let target = Target::parse_request(url)?;
        within(policy.timeouts.connect, TimeoutPhase::Connect, async {
            self.connector.resolve(&target, policy.allow_private).await
        })
        .await
    }

    pub async fn execute(
        &self,
        request: Request,
        options: RequestOptions,
        policy: RequestPolicy,
    ) -> Result<Response, Error> {
        let deadline = policy
            .total_timeout
            .map(|limit| tokio::time::Instant::now() + limit);
        within(
            policy.total_timeout,
            TimeoutPhase::Total,
            self.follow_redirects(request, options, policy, deadline),
        )
        .await
    }

    async fn follow_redirects(
        &self,
        mut request: Request,
        options: RequestOptions,
        policy: RequestPolicy,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Response, Error> {
        for redirects in 0..=options.max_redirects {
            let replay = request.try_clone();
            let follow = redirects < options.max_redirects || !options.return_last_redirect;
            let response = self
                .exchange(&mut request, options, policy, follow, deadline)
                .await?;
            if !follow || !is_redirect(response.status) {
                return Ok(response);
            }
            let Some(location) = response.headers.get(header::LOCATION) else {
                return Ok(response);
            };
            if redirects == options.max_redirects {
                return Err(Error::Redirect("跳转次数超出上限"));
            }
            let location = location
                .to_str()
                .map_err(|_| Error::Redirect("Location 无效"))?;
            let next_url = request
                .url()
                .join(location)
                .map_err(|_| Error::Redirect("Location 不是有效的 URL"))?;
            if next_url.origin() != request.url().origin() {
                strip_redirect_credentials(request.headers_mut());
                request.headers_mut().remove(header::HOST);
            }
            if (matches!(
                response.status,
                StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND
            ) && request.method() == Method::POST)
                || (response.status == StatusCode::SEE_OTHER
                    && !matches!(*request.method(), Method::GET | Method::HEAD))
            {
                *request.method_mut() = Method::GET;
                for name in [
                    header::CONTENT_LENGTH,
                    header::CONTENT_TYPE,
                    header::CONTENT_ENCODING,
                ] {
                    request.headers_mut().remove(name);
                }
            } else if let Some(mut replay) = replay {
                *request.body_mut() = replay.body_mut().take();
            } else {
                return Err(Error::Redirect("无法重放请求体"));
            }
            *request.url_mut() = next_url;
            // 不下载中间正文；未完整读取则断开，下一跳独立取连接（新建仍解析和校验）。
            drop(response);
        }
        unreachable!("重定向循环在达到次数上限时已返回")
    }

    async fn exchange(
        &self,
        request: &mut Request,
        options: RequestOptions,
        policy: RequestPolicy,
        follow: bool,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Response, Error> {
        let url = request.url().clone();
        let target = Target::parse_request(&url)?;
        if request.method() == Method::CONNECT {
            return Err(Error::InvalidRequest("不支持向目标发送 CONNECT"));
        }
        let host = HeaderValue::from_str(&url[Position::BeforeHost..Position::AfterPort])
            .map_err(|_| Error::InvalidRequest("Host 无效"))?;
        let mut replay = request.try_clone();
        let replayable =
            matches!(*request.method(), Method::GET | Method::HEAD) && replay.is_some();
        let mut body = SharedBody::new(
            request
                .body_mut()
                .take()
                .unwrap_or_else(|| RequestBody::from(Vec::new())),
        );
        let mut headers = request.headers().clone();
        for name in [
            header::CONNECTION,
            header::CONTENT_LENGTH,
            header::TRANSFER_ENCODING,
            header::TE,
            header::TRAILER,
            header::UPGRADE,
            header::PROXY_AUTHORIZATION,
            header::PROXY_AUTHENTICATE,
            header::HeaderName::from_static("keep-alive"),
            header::HeaderName::from_static("proxy-connection"),
        ] {
            headers.remove(name);
        }
        if !options.use_request_host || !headers.contains_key(header::HOST) {
            headers.insert(header::HOST, host);
        }
        // 不强制 Connection: close，避免明文 HTTP 上游/CDN 在容器网络栈下提前 RST。
        let key = Key::new(&url, options, policy);
        let pooled = self.pool.take(&key);
        let reused = pooled.is_some();
        let mut connect_budget = policy.timeouts.connect;
        let mut headers_budget = policy.timeouts.response_headers;
        let mut connection = match pooled {
            Some(connection) => connection,
            None => {
                self.open(
                    &target,
                    options,
                    policy,
                    &mut connect_budget,
                    url.scheme() == "https",
                )
                .await?
            }
        };
        let mut retry = reused;
        let response = loop {
            let before = connection.activity.snapshot();
            let result = within_budget(&mut headers_budget, TimeoutPhase::ResponseHeaders, async {
                // is_closed/驱动状态只是一层快照；ready 和实际发送还须处理空闲 FIN 的竞态。
                connection.sender.ready().await?;
                let mut outgoing = HttpRequest::builder()
                    .method(request.method().clone())
                    .uri(&url[Position::BeforePath..Position::AfterQuery])
                    .body(body.attempt(connection.activity.clone()))
                    .map_err(|_| Error::InvalidRequest("请求目标无效"))?;
                *outgoing.headers_mut() = headers.clone();
                Ok(connection.sender.send_request(outgoing).await?)
            })
            .await;
            match result {
                Ok(response) => break response,
                Err(Error::Http(error)) if retry => {
                    // 先停止旧驱动，再读最终计数并恢复请求体，不能与旧请求并行轮询。
                    connection.stop().await;
                    let after = connection.activity.snapshot();
                    let unsent = after.0 == before.0;
                    let no_response = after.1 == before.1;
                    if unsent {
                        if !body.rewind() {
                            return Err(error.into());
                        }
                    } else if no_response && replayable && !error.is_user() {
                        body = SharedBody::new(
                            replay
                                .take()
                                .and_then(|mut request| request.body_mut().take())
                                .unwrap_or_else(|| RequestBody::from(Vec::new())),
                        );
                    } else {
                        return Err(error.into());
                    }
                    // 只允许复用失败触发一次全新连接；总期限和阶段预算均不重置。
                    retry = false;
                    connection = self
                        .open(
                            &target,
                            options,
                            policy,
                            &mut connect_budget,
                            url.scheme() == "https",
                        )
                        .await?;
                }
                Err(error) => return Err(error),
            }
        };
        let (parts, incoming) = response.into_parts();
        let reusable = parts.status != StatusCode::SWITCHING_PROTOCOLS
            && !parts
                .headers
                .get_all(header::CONNECTION)
                .iter()
                .any(|value| {
                    value
                        .as_bytes()
                        .split(|byte| *byte == b',')
                        .any(|token| token.trim_ascii().eq_ignore_ascii_case(b"close"))
                });
        let status_message = parts
            .extensions
            .get::<hyper::ext::ReasonPhrase>()
            .map(|reason| String::from_utf8_lossy(reason.as_bytes()).trim().to_owned())
            .unwrap_or_else(|| parts.status.canonical_reason().unwrap_or_default().into());
        // 跳转的正文不会被读取，不能让它伪造的大 Content-Length 阻止逐跳目标检查。
        if !(follow && is_redirect(parts.status) && parts.headers.contains_key(header::LOCATION))
            && policy
                .max_body_bytes
                .is_some_and(|limit| incoming.size_hint().exact().is_some_and(|n| n > limit))
        {
            return Err(Error::BodyTooLarge(
                policy.max_body_bytes.expect("已检查体上限"),
            ));
        }
        Ok(Response {
            url,
            status: parts.status,
            headers: parts.headers,
            status_message,
            body: ResponseBody {
                inner: Some(incoming),
                connection: Some(connection),
                recycle: reusable.then(|| (Arc::downgrade(&self.pool), key)),
                remaining: policy.max_body_bytes,
                limit: policy.max_body_bytes,
                idle: policy.timeouts.read_idle,
                timer: None,
                deadline: deadline.map(|at| Box::pin(tokio::time::sleep_until(at))),
            },
        })
    }

    async fn open(
        &self,
        target: &Target,
        options: RequestOptions,
        policy: RequestPolicy,
        budget: &mut Option<Duration>,
        tls: bool,
    ) -> Result<Connection, Error> {
        within_budget(budget, TimeoutPhase::Connect, async {
            let activity = Arc::new(Activity::default());
            let io = self
                .connector
                .connect(
                    target,
                    tls,
                    options.insecure,
                    policy.allow_private,
                    activity.clone(),
                )
                .await?;
            let (sender, driver) =
                http1::handshake(TokioIo::new(ObservedIo::http(io, activity.clone()))).await?;
            Ok(Connection {
                sender,
                task: ConnectionTask(tokio::spawn(async move {
                    let _ = driver.await;
                })),
                activity,
            })
        })
        .await
    }
}

pub struct Response {
    pub url: Url,
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub status_message: String,
    pub body: ResponseBody,
}

impl std::fmt::Debug for Response {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 地址常含音源签名，不自动打印 URL 或响应头。
        f.debug_struct("Response")
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

/// 不解压响应内容；同时实现 http_body::Body 与字节 Stream，便于有界下载和音频转发。
pub struct ResponseBody {
    inner: Option<Incoming>,
    connection: Option<Connection>,
    recycle: Option<(Weak<Pool>, Key)>,
    remaining: Option<u64>,
    limit: Option<u64>,
    idle: Option<Duration>,
    timer: Option<Pin<Box<Sleep>>>,
    deadline: Option<Pin<Box<Sleep>>>,
}

pub use hyper::body::Bytes;

impl ResponseBody {
    fn finish(&mut self) {
        self.inner.take();
        self.connection.take();
        self.recycle.take();
        self.timer.take();
        self.deadline.take();
    }

    fn complete(&mut self) {
        self.inner.take();
        if let Some(connection) = self.connection.take()
            && let Some((weak, key)) = self.recycle.take()
            && let Some(pool) = weak.upgrade()
        {
            pool.put(key, connection);
        }
        self.finish();
    }

    pub async fn next_chunk(&mut self) -> Result<Option<Bytes>, Error> {
        while let Some(frame) = self.frame().await {
            if let Ok(bytes) = frame?.into_data() {
                return Ok(Some(bytes));
            }
        }
        Ok(None)
    }

    /// 只用于已经设定总字节上限的索引、插件包、封面等；音频流应按块转发。
    pub async fn collect(mut self) -> Result<Bytes, Error> {
        let mut data = Vec::new();
        while let Some(bytes) = self.next_chunk().await? {
            data.extend_from_slice(&bytes);
        }
        Ok(data.into())
    }
}

impl Body for ResponseBody {
    type Data = Bytes;
    type Error = Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Error>>> {
        let this = self.get_mut();
        if this
            .deadline
            .as_mut()
            .is_some_and(|timer| timer.as_mut().poll(cx).is_ready())
        {
            this.finish();
            return Poll::Ready(Some(Err(Error::Timeout(TimeoutPhase::Total))));
        }
        loop {
            let Some(inner) = &mut this.inner else {
                return Poll::Ready(None);
            };
            match Pin::new(inner).poll_frame(cx) {
                Poll::Ready(Some(Ok(frame))) => {
                    if let Some(data) = frame.data_ref() {
                        if data.is_empty() {
                            continue;
                        }
                        if let Some(remaining) = this.remaining {
                            let Some(left) = remaining.checked_sub(data.len() as u64) else {
                                let limit = this.limit.expect("有剩余额度时必有初始上限");
                                this.finish();
                                return Poll::Ready(Some(Err(Error::BodyTooLarge(limit))));
                            };
                            this.remaining = Some(left);
                        }
                    }
                    this.timer = None;
                    // 固定长度的最后一帧也能证明 EOF；有些调用方看到 is_end_stream 后不再轮询。
                    if this.inner.as_ref().is_some_and(Body::is_end_stream) {
                        this.complete();
                    }
                    return Poll::Ready(Some(Ok(frame)));
                }
                Poll::Ready(Some(Err(error))) => {
                    this.finish();
                    return Poll::Ready(Some(Err(error.into())));
                }
                Poll::Ready(None) => {
                    this.complete();
                    return Poll::Ready(None);
                }
                Poll::Pending => {
                    if let Some(idle) = this.idle
                        && this
                            .timer
                            .get_or_insert_with(|| Box::pin(tokio::time::sleep(idle)))
                            .as_mut()
                            .poll(cx)
                            .is_ready()
                    {
                        this.finish();
                        return Poll::Ready(Some(Err(Error::Timeout(TimeoutPhase::ReadIdle))));
                    }
                    return Poll::Pending;
                }
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.inner.as_ref().is_none_or(Body::is_end_stream)
    }

    fn size_hint(&self) -> SizeHint {
        self.inner
            .as_ref()
            .map_or_else(|| SizeHint::with_exact(0), Body::size_hint)
    }
}

impl Stream for ResponseBody {
    type Item = Result<Bytes, Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let mut this = self;
        loop {
            match this.as_mut().poll_frame(cx) {
                Poll::Ready(Some(Ok(frame))) => {
                    if let Ok(data) = frame.into_data() {
                        return Poll::Ready(Some(Ok(data)));
                    }
                }
                Poll::Ready(Some(Err(error))) => return Poll::Ready(Some(Err(error))),
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

async fn within<T>(
    limit: Option<Duration>,
    phase: TimeoutPhase,
    future: impl Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    match limit {
        Some(limit) => tokio::time::timeout(limit, future)
            .await
            .map_err(|_| Error::Timeout(phase))?,
        None => future.await,
    }
}

/// 同一跳的重试共享剩余阶段预算，不把重新连接的时间计入响应头阶段。
async fn within_budget<T>(
    budget: &mut Option<Duration>,
    phase: TimeoutPhase,
    future: impl Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    let start = tokio::time::Instant::now();
    let result = within(*budget, phase, future).await;
    if let Some(remaining) = budget {
        *remaining = remaining.saturating_sub(start.elapsed());
    }
    result
}

fn is_redirect(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

fn strip_redirect_credentials(headers: &mut HeaderMap) {
    let sensitive = headers
        .iter()
        .filter(|(_, value)| value.is_sensitive())
        .map(|(name, _)| name.clone())
        .collect::<Vec<_>>();
    for name in sensitive {
        headers.remove(name);
    }
    for name in [
        header::AUTHORIZATION,
        header::COOKIE,
        header::REFERER,
        header::ORIGIN,
        header::HeaderName::from_static("x-api-key"),
    ] {
        headers.remove(name);
    }
}
