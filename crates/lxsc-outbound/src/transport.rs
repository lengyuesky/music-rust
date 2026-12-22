//! 唯一的目标分类、解析固定连接与代理隧道实现；宿主和 SDK 不再各自维护。

use std::{
    future::Future,
    io,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use futures_util::{StreamExt, stream::FuturesUnordered};

use base64::{Engine, engine::general_purpose::STANDARD};
use percent_encoding::percent_decode_str;
use reqwest::Url;
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::TcpStream,
};
use tokio_rustls::{
    TlsConnector,
    rustls::{self, pki_types::ServerName},
};
use url::Host;

use crate::{
    Error, Resolver,
    pool::{Activity, ObservedIo},
};

const MAX_PROXY_HEADER_BYTES: u64 = 16 * 1024;

pub(crate) trait Transport: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Transport for T {}
pub(crate) type BoxedIo = Box<dyn Transport>;

#[derive(Clone)]
pub(crate) enum Target {
    Address(SocketAddr),
    Domain(String, u16),
}

impl Target {
    fn from_host(host: Host<impl Into<String>>, port: u16) -> Self {
        match host {
            Host::Domain(domain) => Self::Domain(domain.into(), port),
            Host::Ipv4(ip) => Self::Address(SocketAddr::new(ip.into(), port)),
            Host::Ipv6(ip) => Self::Address(SocketAddr::new(ip.into(), port)),
        }
    }

    pub(crate) fn parse_request(url: &Url) -> Result<Self, Error> {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(Error::InvalidRequest("只支持 HTTP 和 HTTPS"));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(Error::InvalidRequest("不允许在目标 URL 中指定凭据"));
        }
        let port = url
            .port_or_known_default()
            .filter(|port| *port != 0)
            .ok_or(Error::InvalidRequest("端口无效"))?;
        let host = url.host().ok_or(Error::InvalidRequest("缺少主机名"))?;
        Ok(Self::from_host(host, port))
    }

    fn authority(&self) -> String {
        match self {
            Self::Address(addr) => addr.to_string(),
            Self::Domain(host, port) => format!("{host}:{port}"),
        }
    }

    fn server_name(&self) -> Result<ServerName<'static>, Error> {
        match self {
            Self::Address(addr) => Ok(ServerName::IpAddress(addr.ip().into())),
            Self::Domain(host, _) => ServerName::try_from(host.clone())
                .map_err(|_| Error::InvalidRequest("TLS 名称无效")),
        }
    }
}

/// 保留 SDK 的既有分类：IPv4 映射地址先归一化；混合 DNS 结果只保留公网地址。
/// 阻止私网、回环、链路本地、共享地址、文档、基准、组播及保留/转换前缀。
pub fn is_public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => !matches!(
            ip.octets(),
            [0 | 10 | 127 | 224..=255, ..]
                | [100, 64..=127, ..]
                | [169, 254, ..]
                | [172, 16..=31, ..]
                | [192, 0, 0 | 2, _]
                | [192, 88, 99, _]
                | [192, 168, ..]
                | [198, 18..=19, ..]
                | [198, 51, 100, _]
                | [203, 0, 113, _]
        ),
        IpAddr::V6(ip) => {
            let [a, b, ..] = ip.segments();
            (0x2000..=0x3fff).contains(&a)
                && !(a == 0x2001 && (b <= 0x01ff || b == 0x0db8))
                && !matches!(a, 0x2002 | 0x3ffe)
                && !(a == 0x3fff && b <= 0x0fff)
        }
    }
}

pub(crate) struct Connector {
    proxy: Option<Proxy>,
    resolver: Arc<dyn Resolver>,
    tls: TlsConnector,
    insecure_tls: TlsConnector,
}

impl Connector {
    pub(crate) fn new(proxy: Option<&str>, resolver: Arc<dyn Resolver>) -> Result<Self, Error> {
        let proxy = proxy.map(Proxy::parse).transpose()?;
        let roots =
            rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut tls = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .map_err(|_| Error::InvalidConfig("无法初始化 TLS"))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        tls.alpn_protocols = vec![b"http/1.1".to_vec()];
        let mut insecure_tls = tls.clone();
        insecure_tls
            .dangerous()
            .set_certificate_verifier(Arc::new(SkipCertificateVerification(provider)));
        Ok(Self {
            proxy,
            resolver,
            tls: TlsConnector::from(Arc::new(tls)),
            insecure_tls: TlsConnector::from(Arc::new(insecure_tls)),
        })
    }

    pub(crate) async fn resolve(
        &self,
        target: &Target,
        allow_private: bool,
    ) -> Result<Vec<SocketAddr>, Error> {
        let mut addrs = match target {
            Target::Address(addr) => vec![*addr],
            Target::Domain(host, port) => self
                .resolver
                .resolve(host, *port)
                .await
                .map_err(Error::Dns)?,
        };
        if addrs.is_empty() {
            return Err(Error::NoAddress);
        }
        if !allow_private {
            addrs.retain(|addr| is_public(addr.ip()));
            if addrs.is_empty() {
                return Err(Error::PrivateAddress);
            }
        }
        Ok(addrs)
    }

    async fn tcp(&self, target: &Target, allow_private: bool) -> Result<TcpStream, Error> {
        // 只传入这一次解析后筛选的 SocketAddr，竞速阶段不再接触域名。
        let addrs = self.resolve(target, allow_private).await?;
        Ok(
            staggered(addrs, Duration::from_millis(250), |addr| async move {
                let stream = TcpStream::connect(addr).await?;
                stream.set_nodelay(true)?;
                Ok(stream)
            })
            .await?,
        )
    }

    pub(crate) async fn connect(
        &self,
        target: &Target,
        tls: bool,
        insecure: bool,
        allow_private: bool,
        activity: Arc<Activity>,
    ) -> Result<BoxedIo, Error> {
        let mut io: BoxedIo = match &self.proxy {
            None => Box::new(ObservedIo::wire(
                Box::new(self.tcp(target, allow_private).await?),
                activity,
            )),
            Some(proxy) if allow_private && proxy.resolves_remotely() => {
                self.tunnel(proxy, target, activity).await?
            }
            Some(proxy) => {
                // 受限模式下连 socks5h 都只收到本地校验过的数字地址。
                let mut last = Error::NoAddress;
                let mut connected = None;
                for addr in self.resolve(target, allow_private).await? {
                    match self
                        .tunnel(proxy, &Target::Address(addr), activity.clone())
                        .await
                    {
                        Ok(io) => {
                            connected = Some(io);
                            break;
                        }
                        Err(error) => last = error,
                    }
                }
                connected.ok_or(last)?
            }
        };
        if tls {
            io = self.tls(target, io, insecure).await?;
        }
        Ok(io)
    }

    async fn tls(&self, target: &Target, io: BoxedIo, insecure: bool) -> Result<BoxedIo, Error> {
        let connector = if insecure {
            &self.insecure_tls
        } else {
            &self.tls
        };
        Ok(Box::new(
            connector.connect(target.server_name()?, io).await?,
        ))
    }

    async fn tunnel(
        &self,
        proxy: &Proxy,
        target: &Target,
        activity: Arc<Activity>,
    ) -> Result<BoxedIo, Error> {
        // 管理员配置的代理本身是可信端点，允许代理监听在本机或内网。
        let mut io: BoxedIo = Box::new(ObservedIo::wire(
            Box::new(self.tcp(&proxy.endpoint, true).await?),
            activity,
        ));
        match &proxy.kind {
            ProxyKind::Http { tls, auth } => {
                if *tls {
                    io = self.tls(&proxy.endpoint, io, false).await?;
                }
                connect_http_proxy(io, target, auth.as_deref()).await
            }
            ProxyKind::Socks { auth, .. } => {
                connect_socks_proxy(&mut io, target, auth.as_ref()).await?;
                Ok(io)
            }
        }
    }
}

/// 保留首个地址的协议族优先级，各族内部保持解析顺序，然后 IPv6/IPv4 交错。
pub(crate) fn interleave(addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let first_v6 = addrs.first().is_some_and(SocketAddr::is_ipv6);
    let (first, second): (Vec<_>, Vec<_>) = addrs
        .into_iter()
        .partition(|addr| addr.is_ipv6() == first_v6);
    let mut first = first.into_iter();
    let mut second = second.into_iter();
    let mut ordered = Vec::new();
    loop {
        match (first.next(), second.next()) {
            (None, None) => break,
            (a, b) => ordered.extend(a.into_iter().chain(b)),
        }
    }
    ordered
}

/// 所有尝试都在当前 future 内；首个成功或外层取消时，直接丢弃其它连接 future/socket。
/// 注入拨号操作与间隔便于测试黑洞，不依赖公网路由或系统 SYN 重传时长。
pub(crate) async fn staggered<T, F, Fut>(
    addrs: Vec<SocketAddr>,
    delay: Duration,
    connect: F,
) -> io::Result<T>
where
    F: Fn(SocketAddr) -> Fut,
    Fut: Future<Output = io::Result<T>>,
{
    let total = addrs.len();
    let mut addrs = interleave(addrs).into_iter().peekable();
    let Some(first) = addrs.next() else {
        return Err(io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            "没有可用地址",
        ));
    };
    if addrs.peek().is_none() {
        return connect(first).await;
    }
    let attempts = FuturesUnordered::new();
    let dial = |addr| {
        let future = connect(addr);
        async move { (addr, future.await) }
    };
    attempts.push(dial(first));
    let mut attempts = attempts;
    let mut next_start = tokio::time::Instant::now() + delay;
    loop {
        tokio::select! {
            result = attempts.next() => {
                let (addr, result) = result.expect("至少一个连接尝试进行中");
                match result {
                    Ok(connection) => return Ok(connection),
                    Err(error) => {
                        if let Some(next) = addrs.next() {
                            // 无论其它地址是否还在等待，失败都立即启动下一个。
                            attempts.push(dial(next));
                            next_start = tokio::time::Instant::now() + delay;
                        } else if attempts.is_empty() {
                            return Err(io::Error::new(error.kind(), format!(
                                "全部 {total} 个地址连接失败，最后一次 {addr}：{error}"
                            )));
                        }
                    }
                }
            }
            () = tokio::time::sleep_until(next_start), if addrs.peek().is_some() => {
                attempts.push(dial(addrs.next().expect("已检查剩余地址")));
                next_start = tokio::time::Instant::now() + delay;
            }
        }
    }
}

struct Proxy {
    endpoint: Target,
    kind: ProxyKind,
}

enum ProxyKind {
    Http {
        tls: bool,
        auth: Option<String>,
    },
    Socks {
        remote_dns: bool,
        auth: Option<(Vec<u8>, Vec<u8>)>,
    },
}

impl Proxy {
    fn parse(value: &str) -> Result<Self, Error> {
        let invalid = Error::InvalidConfig;
        let url = Url::parse(value).map_err(|_| invalid("代理 URL 无效"))?;
        let default_port = match url.scheme() {
            "http" => 80,
            "https" => 443,
            "socks5" | "socks5h" => 1080,
            _ => return Err(invalid("只支持 HTTP(S) CONNECT 或 SOCKS5(H) 代理")),
        };
        if !matches!(url.path(), "" | "/") || url.query().is_some() || url.fragment().is_some() {
            return Err(invalid("代理 URL 不应包含路径、查询或片段"));
        }
        let port = url.port().unwrap_or(default_port);
        if port == 0 {
            return Err(invalid("代理端口无效"));
        }
        let host = Host::parse(url.host_str().ok_or_else(|| invalid("代理缺少主机名"))?)
            .map_err(|_| invalid("代理主机名无效"))?;
        let endpoint = Target::from_host(host, port);
        let auth = (!url.username().is_empty() || url.password().is_some()).then(|| {
            (
                percent_decode_str(url.username()).collect::<Vec<_>>(),
                percent_decode_str(url.password().unwrap_or("")).collect::<Vec<_>>(),
            )
        });
        let kind = match url.scheme() {
            "http" | "https" => {
                let auth = match auth {
                    Some((mut user, password)) => {
                        if user.contains(&b':')
                            || user.iter().chain(&password).any(u8::is_ascii_control)
                        {
                            return Err(invalid("HTTP 代理认证信息无效"));
                        }
                        user.push(b':');
                        user.extend(password);
                        Some(STANDARD.encode(user))
                    }
                    None => None,
                };
                ProxyKind::Http {
                    tls: url.scheme() == "https",
                    auth,
                }
            }
            _ => {
                if auth.as_ref().is_some_and(|(user, password)| {
                    !(1..=255).contains(&user.len()) || !(1..=255).contains(&password.len())
                }) {
                    return Err(invalid("SOCKS5 代理的用户名和密码长度必须在 1–255 字节内"));
                }
                ProxyKind::Socks {
                    remote_dns: url.scheme() == "socks5h",
                    auth,
                }
            }
        };
        Ok(Self { endpoint, kind })
    }

    fn resolves_remotely(&self) -> bool {
        matches!(
            self.kind,
            ProxyKind::Http { .. }
                | ProxyKind::Socks {
                    remote_dns: true,
                    ..
                }
        )
    }
}

async fn connect_http_proxy(
    mut io: BoxedIo,
    target: &Target,
    auth: Option<&str>,
) -> Result<BoxedIo, Error> {
    let authority = target.authority();
    let mut request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if let Some(auth) = auth {
        request.push_str("Proxy-Authorization: Basic ");
        request.push_str(auth);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    io.write_all(request.as_bytes()).await?;
    io.flush().await?;
    let mut io = BufReader::new(io);
    {
        let mut bounded = (&mut io).take(MAX_PROXY_HEADER_BYTES);
        let mut line = Vec::new();
        bounded.read_until(b'\n', &mut line).await?;
        let Some(status) = line.strip_suffix(b"\r\n") else {
            return Err(Error::Proxy("HTTP CONNECT 响应头不完整或过大"));
        };
        let mut pieces = status.splitn(3, |b| *b == b' ');
        let version = pieces.next();
        let code = pieces.next().unwrap_or_default();
        if !matches!(version, Some(b"HTTP/1.1" | b"HTTP/1.0"))
            || code.len() != 3
            || code[0] != b'2'
            || !code.iter().all(u8::is_ascii_digit)
        {
            return Err(Error::Proxy("代理未接受 HTTP CONNECT"));
        }
        loop {
            line.clear();
            bounded.read_until(b'\n', &mut line).await?;
            if line == b"\r\n" {
                break;
            }
            if !line.ends_with(b"\r\n") {
                return Err(Error::Proxy("HTTP CONNECT 响应头不完整或过大"));
            }
        }
    }
    // 保留同次读取到的隧道字节，不将其作为代理响应正文丢弃。
    Ok(Box::new(io))
}

async fn connect_socks_proxy(
    io: &mut BoxedIo,
    target: &Target,
    auth: Option<&(Vec<u8>, Vec<u8>)>,
) -> Result<(), Error> {
    let method = if auth.is_some() { 2 } else { 0 };
    io.write_all(&[5, 1, method]).await?;
    let mut response = [0; 2];
    io.read_exact(&mut response).await?;
    if response != [5, method] {
        return Err(Error::Proxy("SOCKS5 代理不接受所配置的认证方式"));
    }
    if let Some((user, password)) = auth {
        let mut message = vec![1, user.len() as u8];
        message.extend_from_slice(user);
        message.push(password.len() as u8);
        message.extend_from_slice(password);
        io.write_all(&message).await?;
        io.read_exact(&mut response).await?;
        if response != [1, 0] {
            return Err(Error::Proxy("SOCKS5 代理认证失败"));
        }
    }
    let mut connect = vec![5, 1, 0];
    let port = match target {
        Target::Address(addr) => {
            match addr.ip().to_canonical() {
                IpAddr::V4(ip) => {
                    connect.push(1);
                    connect.extend(ip.octets());
                }
                IpAddr::V6(ip) => {
                    connect.push(4);
                    connect.extend(ip.octets());
                }
            }
            addr.port()
        }
        Target::Domain(host, port) => {
            let length =
                u8::try_from(host.len()).map_err(|_| Error::Proxy("SOCKS5 目标域名过长"))?;
            connect.extend([3, length]);
            connect.extend_from_slice(host.as_bytes());
            *port
        }
    };
    connect.extend(port.to_be_bytes());
    io.write_all(&connect).await?;
    let mut reply = [0; 4];
    io.read_exact(&mut reply).await?;
    if reply[..3] != [5, 0, 0] {
        return Err(Error::Proxy("代理未接受 SOCKS5 CONNECT"));
    }
    let length = match reply[3] {
        1 => 4,
        4 => 16,
        3 => usize::from(io.read_u8().await?),
        _ => return Err(Error::Proxy("SOCKS5 代理回复的地址类型无效")),
    };
    let mut ignored = [0; 257];
    io.read_exact(&mut ignored[..length + 2]).await?;
    Ok(())
}

/// 只跳过证书身份与信任链，保留握手签名校验；对应 SDK 既有 insecure 选项。
#[derive(Debug)]
struct SkipCertificateVerification(Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for SkipCertificateVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}
