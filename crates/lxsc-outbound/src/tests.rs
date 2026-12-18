//! 全部出站测试只连本地服务；公网地址是代理收到的合成目标，不会真的访问公网。

use std::{
    net::Ipv4Addr,
    sync::atomic::{AtomicUsize, Ordering},
};

use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    sync::oneshot,
    task::JoinHandle,
    time::{sleep, timeout},
};

use super::*;

const WAIT: Duration = Duration::from_secs(3);
const OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";

fn get(url: &str) -> Request {
    Request::new(Method::GET, url.parse().unwrap())
}
fn local_policy() -> RequestPolicy {
    RequestPolicy {
        allow_private: true,
        ..RequestPolicy::default()
    }
}
async fn listener() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    (listener, addr)
}
async fn read_head(io: &mut (impl AsyncBufRead + Unpin)) -> String {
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
async fn 出站请求剥离调用方connection头且不强制发送close() {
    let client = Client::new(None).unwrap();
    for values in [
        Vec::new(),
        vec!["close"],
        vec!["keep-alive"],
        vec!["keep-alive", "close"],
    ] {
        let (addr, server) = serve_once(OK).await;
        let mut request = get(&format!("http://{addr}/"));
        for value in values {
            request
                .headers_mut()
                .append(header::CONNECTION, HeaderValue::from_static(value));
        }
        request
            .headers_mut()
            .insert("x-test", HeaderValue::from_static("preserved"));
        let response = client
            .execute(request, RequestOptions::default(), local_policy())
            .await
            .unwrap();
        assert_eq!(response.body.collect().await.unwrap(), "ok");
        let head = timeout(WAIT, server)
            .await
            .unwrap()
            .unwrap()
            .to_ascii_lowercase();
        assert!(
            !head.lines().any(|line| line.starts_with("connection:")),
            "不应发送调用方或强制注入的 Connection 头：{head}"
        );
        assert!(head.contains("x-test: preserved\r\n"));
    }
}

#[tokio::test]
async fn 完整收集响应体后立即关闭上游且不残留空闲连接() {
    // 保持 Client 存活，上游也明确保持连接，EOF 必须来自读体完成后的连接回收。
    let client = Client::new(None).unwrap();
    for response in [
        &b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: keep-alive\r\n\r\nok"[..],
        &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: keep-alive\r\n\r\n2\r\nok\r\n0\r\n\r\n"[..],
    ] {
        let (listener, addr) = listener().await;
        let server = tokio::spawn(async move {
            let mut io = BufReader::new(listener.accept().await.unwrap().0);
            read_head(&mut io).await;
            io.write_all(response).await.unwrap();
            let mut byte = [0];
            assert_eq!(io.read(&mut byte).await.unwrap(), 0);
        });
        let response = client
            .execute(
                get(&format!("http://{addr}/")),
                RequestOptions::default(),
                local_policy(),
            )
            .await
            .unwrap();
        assert_eq!(response.body.collect().await.unwrap(), "ok");
        timeout(WAIT, server)
            .await
            .expect("collect 完成后上游应立即收到 EOF，而非等待空闲超时")
            .unwrap();
    }
}

struct SlowResolver;
impl Resolver for SlowResolver {
    fn resolve<'a>(
        &'a self,
        _host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send + 'a>> {
        Box::pin(async move {
            sleep(Duration::from_secs(1)).await;
            Ok(vec![SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port)])
        })
    }
}

#[tokio::test]
async fn 连接期限也覆盖本地域名解析() {
    let client = Client::with_resolver(None, Arc::new(SlowResolver)).unwrap();
    let policy = RequestPolicy {
        timeouts: Timeouts {
            connect: Some(Duration::from_millis(20)),
            ..Timeouts::default()
        },
        ..local_policy()
    };
    assert!(matches!(
        client
            .execute(get("http://slow.test/"), RequestOptions::default(), policy)
            .await,
        Err(Error::Timeout(TimeoutPhase::Connect))
    ));
}

#[tokio::test]
async fn 取消进行中的完整读体future会断开上游() {
    let (listener, address) = listener().await;
    let server = tokio::spawn(async move {
        let mut io = BufReader::new(listener.accept().await.unwrap().0);
        read_head(&mut io).await;
        io.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\na")
            .await
            .unwrap();
        let mut byte = [0];
        assert_eq!(io.read(&mut byte).await.unwrap(), 0);
    });
    let (ready, parsed) = oneshot::channel();
    let reader = tokio::spawn(async move {
        let response = Client::new(None)
            .unwrap()
            .execute(
                get(&format!("http://{address}/")),
                RequestOptions::default(),
                local_policy(),
            )
            .await
            .unwrap();
        ready.send(()).unwrap();
        response.body.collect().await
    });
    parsed.await.unwrap();
    reader.abort();
    assert!(reader.await.unwrap_err().is_cancelled());
    timeout(WAIT, server).await.unwrap().unwrap();
}

#[test]
fn 拒绝内网本机链路本地与保留地址含映射地址() {
    for ip in [
        "0.1.2.3",
        "10.0.0.1",
        "100.64.0.1",
        "100.127.255.255",
        "127.0.0.1",
        "169.254.169.254",
        "172.16.0.1",
        "172.31.255.255",
        "192.0.0.9",
        "192.0.2.1",
        "192.88.99.1",
        "192.168.1.1",
        "198.18.0.1",
        "198.19.1.1",
        "198.51.100.1",
        "203.0.113.1",
        "224.0.0.1",
        "240.0.0.1",
        "255.255.255.255",
        "::",
        "::1",
        "::ffff:10.0.0.1",
        "::ffff:127.0.0.1",
        "::ffff:169.254.169.254",
        "::ffff:198.18.0.1",
        "64:ff9b::1",
        "100::1",
        "2001:db8::1",
        "2001:1ff::1",
        "2002::1",
        "3ffe::1",
        "3fff:fff::1",
        "fc00::1",
        "fd00::1",
        "fe80::1",
        "ff02::1",
    ] {
        assert!(!is_public(ip.parse().unwrap()), "{ip}");
    }
    for ip in [
        "1.1.1.1",
        "100.63.255.255",
        "100.128.0.0",
        "172.15.255.255",
        "172.32.0.0",
        "::ffff:1.1.1.1",
        "2001:200::1",
        "2606:4700:4700::1111",
    ] {
        assert!(is_public(ip.parse().unwrap()), "{ip}");
    }
}

#[tokio::test]
async fn 本地解析到内网的域名不可连接() {
    let client = Client::new(None).unwrap();
    for address in [
        "http://127.0.0.1/",
        "http://localhost/",
        "http://[::1]/",
        "http://[::ffff:127.0.0.1]/",
    ] {
        assert!(matches!(
            client
                .execute(
                    get(address),
                    RequestOptions::default(),
                    RequestPolicy::default()
                )
                .await,
            Err(Error::PrivateAddress)
        ));
    }
}

struct FixedResolver {
    address: SocketAddr,
    calls: AtomicUsize,
}
impl Resolver for FixedResolver {
    fn resolve<'a>(
        &'a self,
        _host: &'a str,
        _port: u16,
    ) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send + 'a>> {
        Box::pin(async move {
            let attempt = self.calls.fetch_add(1, Ordering::Relaxed);
            if attempt == 0 {
                Ok(vec![self.address])
            } else {
                Ok(vec!["127.0.0.2:1".parse().unwrap()])
            }
        })
    }
}

#[tokio::test]
async fn 解析后固定连接地址而不进行第二次解析() {
    let (addr, server) = serve_once(OK).await;
    let resolver = Arc::new(FixedResolver {
        address: addr,
        calls: AtomicUsize::new(0),
    });
    let client = Client::with_resolver(None, resolver.clone()).unwrap();
    let response = client
        .execute(
            get("http://changing.test/path"),
            RequestOptions::default(),
            local_policy(),
        )
        .await
        .unwrap();
    assert_eq!(response.body.collect().await.unwrap(), "ok");
    assert_eq!(resolver.calls.load(Ordering::Relaxed), 1);
    assert!(
        server
            .await
            .unwrap()
            .to_ascii_lowercase()
            .contains("host: changing.test\r\n")
    );
}

struct PublicResolver;
impl Resolver for PublicResolver {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send + 'a>> {
        Box::pin(async move {
            let ip = if host == "safe.test" {
                "1.1.1.1"
            } else {
                "127.0.0.1"
            };
            Ok(vec![SocketAddr::new(ip.parse().unwrap(), port)])
        })
    }
}

#[tokio::test]
async fn http代理只收到本地校验的数字地址并拒绝重定向到内网() {
    let (listener, addr) = listener().await;
    let server = tokio::spawn(async move {
        let mut io = BufReader::new(listener.accept().await.unwrap().0);
        let connect = read_head(&mut io).await;
        assert!(connect.starts_with("CONNECT 1.1.1.1:80 HTTP/1.1\r\n"));
        assert!(!connect.contains("safe.test"));
        io.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
            .await
            .unwrap();
        let head = read_head(&mut io).await.to_ascii_lowercase();
        assert!(head.contains("host: safe.test\r\n"));
        assert!(head.contains("range: bytes=10-20\r\n"));
        io.write_all(b"HTTP/1.1 302 Found\r\nLocation: http://private.test/\r\nContent-Length: 10000000\r\n\r\n").await.unwrap();
        let mut byte = [0];
        assert_eq!(timeout(WAIT, io.read(&mut byte)).await.unwrap().unwrap(), 0);
        assert!(
            timeout(Duration::from_millis(30), listener.accept())
                .await
                .is_err()
        );
    });
    let client =
        Client::with_resolver(Some(&format!("http://{addr}")), Arc::new(PublicResolver)).unwrap();
    let mut request = get("http://safe.test/start");
    request
        .headers_mut()
        .insert(header::RANGE, HeaderValue::from_static("bytes=10-20"));
    assert!(matches!(
        client
            .execute(
                request,
                RequestOptions::default(),
                RequestPolicy {
                    max_body_bytes: Some(3),
                    ..RequestPolicy::default()
                }
            )
            .await,
        Err(Error::PrivateAddress)
    ));
    timeout(WAIT, server).await.unwrap().unwrap();
}

#[tokio::test]
async fn socks5h受限模式只发送数字地址并保留_ipv6() {
    for (url, expected) in [
        ("http://1.1.1.1/", vec![5, 1, 0, 1, 1, 1, 1, 1, 0, 80]),
        (
            "http://[::ffff:1.1.1.1]/",
            vec![5, 1, 0, 1, 1, 1, 1, 1, 0, 80],
        ),
        ("http://[2606:4700:4700::1111]/", {
            let mut value = vec![5, 1, 0, 4];
            value.extend(
                "2606:4700:4700::1111"
                    .parse::<std::net::Ipv6Addr>()
                    .unwrap()
                    .octets(),
            );
            value.extend([0, 80]);
            value
        }),
        ("http://safe.test/", vec![5, 1, 0, 1, 1, 1, 1, 1, 0, 80]),
    ] {
        let (listener, addr) = listener().await;
        let server = tokio::spawn(async move {
            let mut io = BufReader::new(listener.accept().await.unwrap().0);
            let mut greeting = [0; 3];
            io.read_exact(&mut greeting).await.unwrap();
            assert_eq!(greeting, [5, 1, 0]);
            io.write_all(&[5, 0]).await.unwrap();
            let mut connect = vec![0; expected.len()];
            io.read_exact(&mut connect).await.unwrap();
            assert_eq!(connect, expected);
            io.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await.unwrap();
            read_head(&mut io).await;
            io.write_all(OK).await.unwrap();
        });
        let client =
            Client::with_resolver(Some(&format!("socks5h://{addr}")), Arc::new(PublicResolver))
                .unwrap();
        assert!(matches!(
            client
                .execute(
                    get("http://private.test/"),
                    RequestOptions::default(),
                    RequestPolicy::default()
                )
                .await,
            Err(Error::PrivateAddress)
        ));
        let response = client
            .execute(
                get(url),
                RequestOptions::default(),
                RequestPolicy::default(),
            )
            .await
            .unwrap();
        assert_eq!(response.body.collect().await.unwrap(), "ok");
        timeout(WAIT, server).await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn 连接超时包含代理握手并断开连接() {
    let (listener, addr) = listener().await;
    let server = tokio::spawn(async move {
        let mut io = BufReader::new(listener.accept().await.unwrap().0);
        read_head(&mut io).await;
        let mut byte = [0];
        assert_eq!(io.read(&mut byte).await.unwrap(), 0);
    });
    let client = Client::new(Some(&format!("http://{addr}"))).unwrap();
    let policy = RequestPolicy {
        timeouts: Timeouts {
            connect: Some(Duration::from_millis(30)),
            ..Timeouts::default()
        },
        ..RequestPolicy::default()
    };
    assert!(matches!(
        client
            .execute(get("http://1.1.1.1/"), RequestOptions::default(), policy)
            .await,
        Err(Error::Timeout(TimeoutPhase::Connect))
    ));
    timeout(WAIT, server).await.unwrap().unwrap();
}

#[tokio::test]
async fn 响应头超时和读空闲超时各自生效() {
    for body_started in [false, true] {
        let (listener, addr) = listener().await;
        let server = tokio::spawn(async move {
            let mut io = BufReader::new(listener.accept().await.unwrap().0);
            read_head(&mut io).await;
            if body_started {
                io.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\na")
                    .await
                    .unwrap();
            }
            let mut byte = [0];
            assert_eq!(io.read(&mut byte).await.unwrap(), 0);
        });
        let policy = RequestPolicy {
            timeouts: Timeouts {
                connect: Some(WAIT),
                response_headers: Some(Duration::from_millis(30)),
                read_idle: Some(Duration::from_millis(30)),
            },
            ..local_policy()
        };
        let result = Client::new(None)
            .unwrap()
            .execute(
                get(&format!("http://{addr}/")),
                RequestOptions::default(),
                policy,
            )
            .await;
        if body_started {
            assert!(matches!(
                result.unwrap().body.collect().await,
                Err(Error::Timeout(TimeoutPhase::ReadIdle))
            ));
        } else {
            assert!(matches!(
                result,
                Err(Error::Timeout(TimeoutPhase::ResponseHeaders))
            ));
        }
        timeout(WAIT, server).await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn 总期限同时覆盖响应头与正文() {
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
    let policy = RequestPolicy {
        total_timeout: Some(Duration::from_millis(30)),
        ..local_policy()
    };
    let response = Client::new(None)
        .unwrap()
        .execute(
            get(&format!("http://{addr}/")),
            RequestOptions::default(),
            policy,
        )
        .await
        .unwrap();
    assert!(matches!(
        response.body.collect().await,
        Err(Error::Timeout(TimeoutPhase::Total))
    ));
    timeout(WAIT, server).await.unwrap().unwrap();
}

#[tokio::test]
async fn 固定长度与分块响应都执行体上限() {
    for response in [
        &b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n"[..],
        &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\naa\r\n2\r\nbb\r\n0\r\n\r\n"[..],
    ] {
        let (addr, server) = serve_once(response).await;
        let client = Client::new(None).unwrap();
        let policy = RequestPolicy {
            max_body_bytes: Some(3),
            ..local_policy()
        };
        let result = match client
            .execute(
                get(&format!("http://{addr}/")),
                RequestOptions::default(),
                policy,
            )
            .await
        {
            Ok(response) => response.body.collect().await,
            Err(error) => Err(error),
        };
        assert!(matches!(result, Err(Error::BodyTooLarge(3))));
        server.await.unwrap();
    }
}

#[tokio::test]
async fn 流式响应没有隐含总时长上限() {
    let (listener, addr) = listener().await;
    let server = tokio::spawn(async move {
        let mut io = BufReader::new(listener.accept().await.unwrap().0);
        read_head(&mut io).await;
        io.write_all(
            b"HTTP/1.1 206 Partial Content\r\nContent-Length: 3\r\nX-Test: a\r\nX-Test: b\r\n\r\na",
        )
        .await
        .unwrap();
        sleep(Duration::from_millis(40)).await;
        io.write_all(b"b").await.unwrap();
        sleep(Duration::from_millis(40)).await;
        io.write_all(b"c").await.unwrap();
    });
    let policy = RequestPolicy {
        timeouts: Timeouts {
            connect: Some(Duration::from_millis(30)),
            response_headers: Some(Duration::from_millis(30)),
            read_idle: Some(Duration::from_millis(70)),
        },
        ..local_policy()
    };
    let response = Client::new(None)
        .unwrap()
        .execute(
            get(&format!("http://{addr}/")),
            RequestOptions::default(),
            policy,
        )
        .await
        .unwrap();
    assert_eq!(response.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers.get_all("x-test").iter().count(), 2);
    assert_eq!(response.body.collect().await.unwrap(), "abc");
    server.await.unwrap();
}

#[tokio::test]
async fn 取消响应头等待或丢弃响应体都会断开连接() {
    for body_started in [false, true] {
        let (listener, addr) = listener().await;
        let (sent, seen) = oneshot::channel();
        let server = tokio::spawn(async move {
            let mut io = BufReader::new(listener.accept().await.unwrap().0);
            read_head(&mut io).await;
            if body_started {
                io.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\na")
                    .await
                    .unwrap();
            }
            sent.send(()).unwrap();
            let mut byte = [0];
            assert_eq!(io.read(&mut byte).await.unwrap(), 0);
        });
        let request = tokio::spawn(async move {
            Client::new(None)
                .unwrap()
                .execute(
                    get(&format!("http://{addr}/")),
                    RequestOptions::default(),
                    local_policy(),
                )
                .await
        });
        timeout(WAIT, seen).await.unwrap().unwrap();
        if body_started {
            drop(request.await.unwrap().unwrap());
        } else {
            request.abort();
            assert!(request.await.unwrap_err().is_cancelled());
        }
        timeout(WAIT, server).await.unwrap().unwrap();
    }
}
