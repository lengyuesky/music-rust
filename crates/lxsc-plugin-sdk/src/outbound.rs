//! 插件主动通过 SDK 发起的出站 HTTP 请求；这不是原生插件的进程沙箱。
//! 地址、DNS 固定连接、代理与逐跳重定向委托给宿主共用的 lxsc-outbound。
//! 完整读体后可短时复用已校验 IP 的连接，私网许可与 insecure 策略分别隔离；
//! 提前丢弃/超时/超限仍断开，空闲 15 秒主动关闭，独立 Client 不共享池。

use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use lxsc_outbound::{Bytes, Client, RequestPolicy, Timeouts};
use lxsc_proto::NetworkConfig;
use reqwest::{Request, StatusCode, Url, header::HeaderMap};
use serde::de::DeserializeOwned;
use tokio::{sync::Notify, time::timeout};

/// 保留开发库原有公开类型及 Debug 名称，具体网络行为委托给共用库。
#[derive(Clone, Copy, Debug)]
pub struct OutboundRequestOptions {
    /// 仅跳过目标服务器的证书链和名称校验；代理的 TLS 仍校验证书。
    pub insecure: bool,
    pub max_redirects: usize,
    /// 到达重定向上限时返回最后一个响应，兼容 needle 的 follow_max。
    pub return_last_redirect: bool,
    /// 允许自定义 Host；连接地址和 TLS 名称仍只取自经过校验的 URL。
    pub use_request_host: bool,
}

impl Default for OutboundRequestOptions {
    fn default() -> Self {
        let options = lxsc_outbound::RequestOptions::default();
        Self {
            insecure: options.insecure,
            max_redirects: options.max_redirects,
            return_last_redirect: options.return_last_redirect,
            use_request_host: options.use_request_host,
        }
    }
}

impl OutboundRequestOptions {
    fn into_core(self) -> lxsc_outbound::RequestOptions {
        lxsc_outbound::RequestOptions {
            insecure: self.insecure,
            max_redirects: self.max_redirects,
            return_last_redirect: self.return_last_redirect,
            use_request_host: self.use_request_host,
        }
    }
}

#[cfg(test)]
use lxsc_outbound::is_public;
#[cfg(test)]
use reqwest::{
    Method,
    header::{self, HeaderValue},
};
#[cfg(test)]
use std::net::SocketAddr;
#[cfg(test)]
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum OutboundError {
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
    #[error("出站请求超时")]
    Timeout,
    #[error("出站响应体超过 {0} 字节")]
    BodyTooLarge(usize),
}

/// 使用一份固定网络配置的客户端；克隆共享该配置的并发上限。
#[derive(Clone)]
pub struct OutboundClient {
    inner: Arc<ClientInner>,
}

struct ClientInner {
    client: Client,
    allow_private: bool,
    permits: Arc<Quota>,
    max_concurrent: usize,
    timeout: Duration,
    max_body_bytes: usize,
}

// 重新配置不清零在途计数。新请求仍按新快照的上限和老连接一起排队。
#[derive(Debug, Default)]
struct Quota {
    active: AtomicUsize,
    released: Notify,
}

impl Quota {
    async fn acquire(self: &Arc<Self>, limit: usize) -> Permit {
        loop {
            let released = self.released.notified();
            tokio::pin!(released);
            released.as_mut().enable();
            if self
                .active
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                    (n < limit).then(|| n + 1)
                })
                .is_ok()
            {
                return Permit(self.clone());
            }
            released.await;
        }
    }
}

#[derive(Debug)]
struct Permit(Arc<Quota>);

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::Relaxed);
        self.0.released.notify_waiters();
    }
}

/// 读完整且通过大小检查的响应。体不做内容解压，也不暴露底层连接。
#[derive(Debug)]
pub struct OutboundResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub url: Url,
    pub body: Bytes,
}

/// 附带 HTTP/1 原始原因短语的响应；直到被消费或丢弃才释放出站额度，限制回调积压的正文。
/// 原有 OutboundResponse 的字段和构造方式保持不变，execute 仍在返回时释放额度。
#[derive(Debug)]
pub struct OutboundDetails {
    pub response: OutboundResponse,
    pub status_message: String,
    /// 请求实际使用的快照上限，供透明解压继续使用同一份限制。
    pub max_body_bytes: usize,
    permit: Option<Permit>,
}

impl OutboundResponse {
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, serde_json::Error> {
        serde_json::from_slice(&self.body)
    }
}

impl OutboundClient {
    pub fn new(config: &NetworkConfig) -> Result<Self, OutboundError> {
        Self::build(config, Arc::default())
    }

    pub(crate) fn reconfigure(&self, config: &NetworkConfig) -> Result<Self, OutboundError> {
        Self::build(config, self.inner.permits.clone())
    }

    fn build(config: &NetworkConfig, permits: Arc<Quota>) -> Result<Self, OutboundError> {
        if config.max_concurrent == 0 {
            return Err(OutboundError::InvalidConfig("maxConcurrent 必须大于零"));
        }
        if config.timeout_ms == 0 {
            return Err(OutboundError::InvalidConfig("timeoutMs 必须大于零"));
        }
        Ok(Self {
            inner: Arc::new(ClientInner {
                client: Client::new(config.proxy.as_deref()).map_err(OutboundError::from_core)?,
                allow_private: config.allow_private,
                permits,
                max_concurrent: config.max_concurrent,
                timeout: Duration::from_millis(config.timeout_ms),
                max_body_bytes: config.max_body_bytes,
            }),
        })
    }

    /// 总超时覆盖并发排队、所有跳转、连接和读体；请求自带的超时只能收紧上限。
    pub async fn execute(&self, request: Request) -> Result<OutboundResponse, OutboundError> {
        self.execute_with_options(request, OutboundRequestOptions::default())
            .await
    }

    pub async fn execute_with_options(
        &self,
        request: Request,
        options: OutboundRequestOptions,
    ) -> Result<OutboundResponse, OutboundError> {
        self.execute_detailed(request, options)
            .await
            .map(|details| details.response)
    }

    /// 兼容 Node statusMessage，保留原始原因短语及详细响应的额度释放时机。
    pub async fn execute_detailed(
        &self,
        request: Request,
        options: OutboundRequestOptions,
    ) -> Result<OutboundDetails, OutboundError> {
        let limit = request
            .timeout()
            .map_or(self.inner.timeout, |v| self.inner.timeout.min(*v));
        timeout(limit, async {
            let permit = self.inner.permits.acquire(self.inner.max_concurrent).await;
            let response = self
                .inner
                .client
                .execute(
                    request,
                    options.into_core(),
                    RequestPolicy {
                        allow_private: self.inner.allow_private,
                        max_body_bytes: Some(self.inner.max_body_bytes as u64),
                        total_timeout: None,
                        timeouts: Timeouts::none(),
                    },
                )
                .await
                .map_err(OutboundError::from_core)?;
            let body = response
                .body
                .collect()
                .await
                .map_err(OutboundError::from_core)?;
            let mut details = OutboundDetails {
                response: OutboundResponse {
                    status: response.status,
                    headers: response.headers,
                    url: response.url,
                    body,
                },
                status_message: response.status_message,
                max_body_bytes: self.inner.max_body_bytes,
                permit: None,
            };
            details.permit = Some(permit);
            Ok(details)
        })
        .await
        .map_err(|_| OutboundError::Timeout)?
    }
}

impl OutboundError {
    fn from_core(error: lxsc_outbound::Error) -> Self {
        use lxsc_outbound::Error as E;
        match error {
            E::InvalidConfig(v) => Self::InvalidConfig(v),
            E::InvalidRequest(v) => Self::InvalidRequest(v),
            E::PrivateAddress => Self::PrivateAddress,
            E::NoAddress => Self::NoAddress,
            E::Dns(v) => Self::Dns(v),
            E::Transport(v) => Self::Transport(v),
            E::Http(v) => Self::Http(v),
            E::Proxy(v) => Self::Proxy(v),
            E::Redirect(v) => Self::Redirect(v),
            E::Timeout(_) => Self::Timeout,
            E::BodyTooLarge(v) => Self::BodyTooLarge(v as usize),
            _ => Self::InvalidRequest("出站请求失败"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle};

    use super::*;

    const OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";

    fn config(allow_private: bool) -> NetworkConfig {
        NetworkConfig {
            proxy: None,
            allow_private,
            max_concurrent: 1,
            timeout_ms: 3000,
            max_body_bytes: 1024,
        }
    }

    fn get(url: &str) -> Request {
        Request::new(Method::GET, url.parse().unwrap())
    }

    async fn listener() -> (TcpListener, SocketAddr) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        (listener, addr)
    }

    async fn read_head(io: &mut (impl tokio::io::AsyncBufRead + Unpin)) -> String {
        let mut head = String::new();
        loop {
            let mut line = String::new();
            assert!(io.read_line(&mut line).await.unwrap() > 0);
            head.push_str(&line);
            if line == "\r\n" {
                return head;
            }
        }
    }

    async fn serve_once(response: &'static [u8]) -> (SocketAddr, JoinHandle<String>) {
        let (listener, addr) = listener().await;
        let server = tokio::spawn(async move {
            let mut io = BufReader::new(listener.accept().await.unwrap().0);
            let head = read_head(&mut io).await;
            io.write_all(response).await.unwrap();
            head
        });
        (addr, server)
    }

    #[tokio::test]
    async fn 请求选项保留原始原因短语并可返回最后跳转() {
        let (addr, server) = serve_once(
            b"HTTP/1.1 302 Custom reason\r\nLocation: /next\r\nContent-Length: 4\r\n\r\nlast",
        )
        .await;
        let client = OutboundClient::new(&config(true)).unwrap();
        let mut request = get(&format!("http://{addr}/start"));
        request
            .headers_mut()
            .insert(header::HOST, HeaderValue::from_static("virtual.test"));
        let details = client
            .execute_detailed(
                request,
                OutboundRequestOptions {
                    max_redirects: 0,
                    return_last_redirect: true,
                    use_request_host: true,
                    ..OutboundRequestOptions::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(details.status_message, "Custom reason");
        assert_eq!(details.response.status, StatusCode::FOUND);
        assert_eq!(details.response.body, "last".as_bytes());
        assert!(
            server
                .await
                .unwrap()
                .to_ascii_lowercase()
                .contains("host: virtual.test\r\n")
        );
    }

    #[tokio::test]
    async fn 详细响应消费前持有额度而旧接口保持原有释放时机() {
        let (addr, server) = serve_once(OK).await;
        let client = OutboundClient::new(&config(true)).unwrap();
        let details = client
            .execute_detailed(
                get(&format!("http://{addr}/")),
                OutboundRequestOptions::default(),
            )
            .await
            .unwrap();
        server.await.unwrap();
        let mut request = get(&format!("http://{addr}/"));
        *request.timeout_mut() = Some(Duration::from_millis(20));
        assert!(matches!(
            client.execute(request).await,
            Err(OutboundError::Timeout)
        ));
        drop(details);
        let (addr, server) = serve_once(OK).await;
        let response = client
            .execute(get(&format!("http://{addr}/")))
            .await
            .unwrap();
        assert_eq!(response.body, "ok".as_bytes());
        server.await.unwrap();
        let (addr, server) = serve_once(OK).await;
        // 上一个 OutboundResponse 仍在作用域内也不再占用额度。
        assert_eq!(
            client
                .execute(get(&format!("http://{addr}/")))
                .await
                .unwrap()
                .body,
            "ok".as_bytes()
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn 跳过证书校验不能跳过内网目标校验() {
        let client = OutboundClient::new(&config(false)).unwrap();
        assert!(matches!(
            client
                .execute_with_options(
                    get("https://127.0.0.1:443/"),
                    OutboundRequestOptions {
                        insecure: true,
                        ..OutboundRequestOptions::default()
                    }
                )
                .await,
            Err(OutboundError::PrivateAddress)
        ));
    }

    #[test]
    fn distinguishes_public_and_special_addresses() {
        for addr in [
            "0.0.0.0",
            "10.2.3.4",
            "100.64.1.2",
            "127.9.8.7",
            "169.254.1.1",
            "172.31.0.1",
            "192.0.0.9",
            "192.0.2.1",
            "192.168.0.1",
            "198.18.0.1",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "64:ff9b::1",
            "2001::1",
            "2001:db8::1",
            "2002::1",
            "3fff:123::1",
            "fc00::1",
            "fe80::1",
            "ff00::1",
        ] {
            assert!(!is_public(addr.parse().unwrap()), "{addr}");
        }
        for addr in ["1.1.1.1", "::ffff:1.1.1.1", "2606:4700:4700::1111"] {
            assert!(is_public(addr.parse().unwrap()), "{addr}");
        }
    }

    #[tokio::test]
    async fn private_literal_and_resolved_private_name_require_opt_in() {
        let (addr, server) = serve_once(OK).await;
        let restricted = OutboundClient::new(&config(false)).unwrap();
        for url in [
            format!("http://{addr}/"),
            format!("http://localhost:{}/", addr.port()),
        ] {
            assert!(matches!(
                restricted.execute(get(&url)).await,
                Err(OutboundError::PrivateAddress)
            ));
        }
        let permitted = OutboundClient::new(&config(true)).unwrap();
        let mut request = get(&format!("http://localhost:{}/path?x=y#frag", addr.port()));
        request
            .headers_mut()
            .insert(header::HOST, HeaderValue::from_static("ignored.test"));
        let response = permitted.execute(request).await.unwrap();
        assert_eq!(response.status, StatusCode::OK);
        assert_eq!(&response.body[..], b"ok");
        let head = server.await.unwrap().to_ascii_lowercase();
        assert!(head.starts_with("get /path?x=y http/1.1\r\n"));
        assert!(head.contains(&format!("host: localhost:{}\r\n", addr.port())));
    }

    #[tokio::test]
    async fn http_proxy_tunnels_ip_and_rechecks_redirect_before_connecting() {
        let (listener, addr) = listener().await;
        let server = tokio::spawn(async move {
            let mut io = BufReader::new(listener.accept().await.unwrap().0);
            let connect = read_head(&mut io).await;
            assert!(connect.starts_with("CONNECT 1.1.1.1:80 HTTP/1.1\r\nHost: 1.1.1.1:80\r\n"));
            assert!(connect.contains("Proxy-Authorization: Basic dXNlcjpwYXNz\r\n"));
            io.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                .await
                .unwrap();
            let head = read_head(&mut io).await.to_ascii_lowercase();
            assert!(head.starts_with("get /start http/1.1\r\n"));
            assert!(head.contains("host: 1.1.1.1\r\n"));
            assert!(!head.contains("proxy-authorization"));
            // 不提供跳转的正文：客户端应丢弃该连接并检查下一跳。
            io.write_all(b"HTTP/1.1 302 Found\r\nLocation: http://localhost:80/\r\nContent-Length: 100\r\n\r\n")
                .await.unwrap();
            let mut byte = [0; 1];
            assert_eq!(io.read(&mut byte).await.unwrap(), 0);
        });
        let mut params = config(false);
        params.proxy = Some(format!("http://user:p%61ss@{addr}"));
        let client = OutboundClient::new(&params).unwrap();
        let mut request = get("http://1.1.1.1/start");
        request.headers_mut().insert(
            header::PROXY_AUTHORIZATION,
            HeaderValue::from_static("must-not-forward"),
        );
        assert!(matches!(
            client.execute(request).await,
            Err(OutboundError::PrivateAddress)
        ));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn restricted_socks5h_sends_only_numeric_destination() {
        let (listener, addr) = listener().await;
        let server = tokio::spawn(async move {
            let mut io = BufReader::new(listener.accept().await.unwrap().0);
            let mut greeting = [0; 3];
            io.read_exact(&mut greeting).await.unwrap();
            assert_eq!(greeting, [5, 1, 0]);
            io.write_all(&[5, 0]).await.unwrap();
            let mut connect = [0; 10];
            io.read_exact(&mut connect).await.unwrap();
            assert_eq!(connect, [5, 1, 0, 1, 1, 1, 1, 1, 0, 80]);
            io.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await.unwrap();
            let head = read_head(&mut io).await;
            assert!(head.starts_with("GET / HTTP/1.1\r\n"));
            io.write_all(OK).await.unwrap();
        });
        let mut params = config(false);
        params.proxy = Some(format!("socks5h://{addr}"));
        let client = OutboundClient::new(&params).unwrap();
        assert!(matches!(
            client.execute(get("http://localhost:80/")).await,
            Err(OutboundError::PrivateAddress)
        ));
        assert_eq!(
            &client.execute(get("http://1.1.1.1/")).await.unwrap().body[..],
            b"ok"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn unrestricted_socks5h_can_resolve_name_remotely() {
        let (listener, addr) = listener().await;
        let server = tokio::spawn(async move {
            let mut io = BufReader::new(listener.accept().await.unwrap().0);
            let mut greeting = [0; 3];
            io.read_exact(&mut greeting).await.unwrap();
            assert_eq!(greeting, [5, 1, 2]);
            io.write_all(&[5, 2]).await.unwrap();
            let mut auth = [0; 5];
            io.read_exact(&mut auth).await.unwrap();
            assert_eq!(&auth, b"\x01\x01u\x01p");
            io.write_all(&[1, 0]).await.unwrap();
            let mut connect = [0; 18];
            io.read_exact(&mut connect).await.unwrap();
            assert_eq!(&connect, b"\x05\x01\x00\x03\x0bremote.test\x00\x50");
            io.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await.unwrap();
            let head = read_head(&mut io).await.to_ascii_lowercase();
            assert!(head.contains("host: remote.test\r\n"));
            io.write_all(OK).await.unwrap();
        });
        let mut params = config(true);
        params.proxy = Some(format!("socks5h://u:p@{addr}"));
        let client = OutboundClient::new(&params).unwrap();
        assert_eq!(
            &client
                .execute(get("http://remote.test/"))
                .await
                .unwrap()
                .body[..],
            b"ok"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn redirect_between_origins_strips_credentials() {
        let (target, final_server) = serve_once(OK).await;
        let (listener, first) = listener().await;
        let server = tokio::spawn(async move {
            let mut io = BufReader::new(listener.accept().await.unwrap().0);
            let head = read_head(&mut io).await.to_ascii_lowercase();
            assert!(head.contains("authorization: bearer secret\r\n"));
            io.write_all(format!("HTTP/1.1 303 See Other\r\nLocation: http://{target}/final\r\nContent-Length: 0\r\n\r\n").as_bytes()).await.unwrap();
        });
        let mut request = get(&format!("http://{first}/start"));
        request.headers_mut().insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer secret"),
        );
        request
            .headers_mut()
            .insert(header::COOKIE, HeaderValue::from_static("token=secret"));
        let mut private = HeaderValue::from_static("another-secret");
        private.set_sensitive(true);
        request.headers_mut().insert("x-custom-token", private);
        let response = OutboundClient::new(&config(true))
            .unwrap()
            .execute(request)
            .await
            .unwrap();
        assert_eq!(response.url.path(), "/final");
        let head = final_server.await.unwrap().to_ascii_lowercase();
        assert!(!head.contains("secret"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn limits_fixed_and_chunked_responses() {
        let client = OutboundClient::new(&NetworkConfig {
            max_body_bytes: 3,
            ..config(true)
        })
        .unwrap();
        for response in [
            &b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n"[..],
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\naa\r\n2\r\nbb\r\n0\r\n\r\n"[..],
        ] {
            let (addr, server) = serve_once(response).await;
            assert!(matches!(client.execute(get(&format!("http://{addr}/"))).await, Err(OutboundError::BodyTooLarge(3))));
            server.await.unwrap();
        }
        let (addr, server) = serve_once(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabc").await;
        assert_eq!(
            &client
                .execute(get(&format!("http://{addr}/")))
                .await
                .unwrap()
                .body[..],
            b"abc"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn timeout_covers_waiting_for_complete_body() {
        let (listener, addr) = listener().await;
        let server = tokio::spawn(async move {
            let mut io = BufReader::new(listener.accept().await.unwrap().0);
            read_head(&mut io).await;
            io.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\na")
                .await
                .unwrap();
            let mut byte = [0];
            assert_eq!(io.read(&mut byte).await.unwrap(), 0);
        });
        let client = OutboundClient::new(&NetworkConfig {
            timeout_ms: 200,
            ..config(true)
        })
        .unwrap();
        assert!(matches!(
            client.execute(get(&format!("http://{addr}/"))).await,
            Err(OutboundError::Timeout)
        ));
        timeout(Duration::from_secs(1), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn concurrency_permit_counts_body_reads_and_queue_time() {
        let (listener, addr) = listener().await;
        let (headers_sent, headers_seen) = oneshot::channel();
        let (release, finish) = oneshot::channel();
        let server = tokio::spawn(async move {
            let mut io = BufReader::new(listener.accept().await.unwrap().0);
            read_head(&mut io).await;
            io.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\na")
                .await
                .unwrap();
            headers_sent.send(()).unwrap();
            tokio::select! {
                done = finish => done.unwrap(),
                _ = listener.accept() => panic!("读完第一个响应体前不应建立第二个连接"),
            }
            io.write_all(b"b").await.unwrap();
        });
        let client = OutboundClient::new(&config(true)).unwrap();
        let first = tokio::spawn({
            let client = client.clone();
            async move { client.execute(get(&format!("http://{addr}/"))).await }
        });
        timeout(Duration::from_secs(2), headers_seen)
            .await
            .unwrap()
            .unwrap();
        let mut queued = get(&format!("http://{addr}/"));
        *queued.timeout_mut() = Some(Duration::from_millis(50));
        let updated = client.reconfigure(&config(true)).unwrap();
        assert!(matches!(
            updated.execute(queued).await,
            Err(OutboundError::Timeout)
        ));
        release.send(()).unwrap();
        assert_eq!(&first.await.unwrap().unwrap().body[..], b"ab");
        server.await.unwrap();
    }
}
