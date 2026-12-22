//! 宿主自己的出站 HTTP 客户端，与 plugins::client 的 Unix 控制面通信分开。
//!
//! 目标地址策略只有 lxsc-outbound 一份实现：每跳独立取连接，新建时本地解析并固定
//! 地址，仅公网模式下 CONNECT / SOCKS5H 也只收到已校验的数字地址。
//! 短时复用不会重新解析 DNS，且私网许可/证书策略隔离；完整读体才归还，15 秒主动过期。
//! 代理固定取自启动配置 config.proxy；允许私网按请求读取运行时设置快照。
//!
//! 主要消费者：
//! - 封面：跟随运行时私网策略；公网缓存作用域设置 public_only=true，8 MiB 上限，
//!   总期限由封面合并任务控制；不透传客户端头。
//! - 自定义歌词：跟随运行时私网策略；公网缓存作用域设置 public_only=true，
//!   5 秒总期限、256 KiB 正文上限。
//! - H4 音频探测：带 Range、Accept-Encoding: identity，读取有界前缀后丢弃或放回流；
//!   转发用 max_body_bytes=None、total_timeout=None，保留状态、最终 URL 和全部头，
//!   将 response.body 交给 axum::body::Body::new。总时长不受限，仍有读空闲超时。
//! - H2 索引/插件包：显式设置 max_body_bytes 和 total_timeout；可 collect 到内存，
//!   插件包更适合 next_chunk 边读边落盘和计算哈希。不能先读完再检查大小。
//!
//! 仅公网请求例：Request::new(Method::GET, url)，request.headers_mut().insert(RANGE, ...)，
//! state.outbound.execute(request, RequestOptions { max_body_bytes: Some(256 * 1024),
//! total_timeout: Some(Duration::from_secs(5)), public_only: true, ..Default::default() }).await。
//! response.status / headers / url 均可直接读取；response.body.collect().await 返回 Bytes。
//! 丢弃请求 future、未完成的读体 future 或响应体仍会中止连接驱动，不留下分离的下载任务。

use std::time::Duration;

use async_trait::async_trait;
use http::HeaderMap;
use lxsc_proto::{ErrorCode, PluginError};
use reqwest::{Method, Request, Url, header};

use crate::{
    catalog::{MetadataHttp, MetadataHttpResponse},
    config::Config,
    settings::SettingsService,
};

pub(crate) use lxsc_outbound::{Response, Timeouts};

#[cfg(test)]
#[path = "outbound_tests.rs"]
mod tests;

#[derive(Debug, thiserror::Error)]
pub(crate) enum OutboundError {
    #[error(transparent)]
    Network(#[from] lxsc_outbound::Error),
}

/// 每个用途自行指定体上限与可选总期限，音频流不设置总量上限。
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RequestOptions {
    pub(crate) max_body_bytes: Option<u64>,
    pub(crate) total_timeout: Option<Duration>,
    /// 显式收紧为仅公网，不受管理员允许私网的运行时设置放宽。
    pub(crate) public_only: bool,
    pub(crate) timeouts: Timeouts,
    /// 跳转次数、目标 TLS 与自定义 Host 的兼容选项，均不改变地址校验。
    pub(crate) http: lxsc_outbound::RequestOptions,
}

#[derive(Clone)]
pub(crate) struct OutboundClient {
    // 配置出错时请求失败，绝不能悄悄忽略已配置的代理而改为直连。
    client: Result<lxsc_outbound::Client, &'static str>,
    settings: SettingsService,
}

impl OutboundClient {
    pub(crate) fn new(config: &Config, settings: SettingsService) -> Self {
        let client =
            lxsc_outbound::Client::new(config.proxy.as_deref()).map_err(|error| match error {
                lxsc_outbound::Error::InvalidConfig(message) => message,
                _ => "无法初始化出站客户端",
            });
        Self { client, settings }
    }

    fn client(&self) -> Result<&lxsc_outbound::Client, OutboundError> {
        self.client
            .as_ref()
            .map_err(|message| lxsc_outbound::Error::InvalidConfig(message).into())
    }

    pub(crate) fn allow_private(&self) -> bool {
        self.settings.snapshot().network_allow_private
    }

    pub(crate) async fn execute(
        &self,
        request: Request,
        options: RequestOptions,
    ) -> Result<Response, OutboundError> {
        let started = tokio::time::Instant::now();
        let send = async {
            // public_only 不查询允许内网的设置，也不会因设置变化而被放宽。
            let allow_private =
                !options.public_only && self.settings.snapshot().network_allow_private;
            Ok(self
                .client()?
                .execute(
                    request,
                    options.http,
                    lxsc_outbound::RequestPolicy {
                        allow_private,
                        max_body_bytes: options.max_body_bytes,
                        total_timeout: options
                            .total_timeout
                            .map(|limit| limit.saturating_sub(started.elapsed())),
                        timeouts: options.timeouts,
                    },
                )
                .await?)
        };
        match options.total_timeout {
            Some(limit) => tokio::time::timeout(limit, send).await.map_err(|_| {
                OutboundError::Network(lxsc_outbound::Error::Timeout(
                    lxsc_outbound::TimeoutPhase::Total,
                ))
            })?,
            None => send.await,
        }
    }

    /// 按当前运行时私网策略检查封面跳转目标；检查不会向该地址建立连接。
    pub(crate) async fn validate_url(&self, url: &Url) -> Result<(), OutboundError> {
        self.client()?
            .validate_url(
                url,
                lxsc_outbound::RequestPolicy {
                    allow_private: self.allow_private(),
                    ..lxsc_outbound::RequestPolicy::default()
                },
            )
            .await?;
        Ok(())
    }
}

/// 自定义歌词复用同一有界请求；公网缓存作用域固定仅公网，其余调用跟随实时设置。
#[async_trait]
impl MetadataHttp for OutboundClient {
    async fn get(
        &self,
        url: &str,
        headers: HeaderMap,
    ) -> Result<Option<MetadataHttpResponse>, PluginError> {
        // 普通调用不固定公网，仍由 execute 读取实时设置。
        self.get_scoped(url, headers, true).await
    }

    async fn get_scoped(
        &self,
        url: &str,
        headers: HeaderMap,
        allow_private: bool,
    ) -> Result<Option<MetadataHttpResponse>, PluginError> {
        let url = Url::parse(url)
            .map_err(|_| PluginError::new(ErrorCode::BadRequest, "自定义歌词地址无效"))?;
        let mut request = Request::new(Method::GET, url);
        *request.headers_mut() = headers;
        let response = self
            .execute(
                request,
                RequestOptions {
                    public_only: !allow_private,
                    total_timeout: Some(Duration::from_secs(5)),
                    max_body_bytes: Some(256 * 1024),
                    ..RequestOptions::default()
                },
            )
            .await
            .map_err(metadata_error)?;
        let status = response.status.as_u16();
        let content_type = response
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        // 体读取仍受 execute 设置的同一总截止时间和有界流约束，不是读完再检查。
        let body = response
            .body
            .collect()
            .await
            .map_err(OutboundError::from)
            .map_err(metadata_error)?;
        Ok(Some(MetadataHttpResponse {
            status,
            content_type,
            body: body.to_vec(),
        }))
    }
}

fn metadata_error(error: OutboundError) -> PluginError {
    let code = if matches!(
        error,
        OutboundError::Network(lxsc_outbound::Error::Timeout(_))
    ) {
        ErrorCode::Timeout
    } else {
        ErrorCode::Upstream
    };
    PluginError::new(code, "自定义歌词安全出站失败")
}
