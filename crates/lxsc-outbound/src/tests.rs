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
async fn 完整收集固定长度与分块响应体后复用同一连接() {
    for wire in [
        &b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: keep-alive\r\n\r\nok"[..],
        &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: keep-alive\r\n\r\n2\r\nok\r\n0\r\n\r\n"[..],
    ] {
        let client = Client::new(None).unwrap();
        let (listener, addr) = listener().await;
        let accepts = Arc::new(AtomicUsize::new(0));
        let count = accepts.clone();
        let server = tokio::spawn(async move {
            let mut io = BufReader::new(listener.accept().await.unwrap().0);
            count.fetch_add(1, Ordering::Relaxed);
            for _ in 0..2 {
                tokio::select! {
                    _ = read_head(&mut io) => {},
                    _ = listener.accept() => panic!("完整读体后不应新建连接"),
                }
                io.write_all(wire).await.unwrap();
            }
            let mut byte = [0];
            assert_eq!(io.read(&mut byte).await.unwrap(), 0);
        });
        for _ in 0..2 {
            let response = client
                .execute(
                    get(&format!("http://{addr}/")),
                    RequestOptions::default(),
                    local_policy(),
                )
                .await
                .unwrap();
            assert_eq!(response.body.collect().await.unwrap(), "ok");
        }
        assert_eq!(accepts.load(Ordering::Relaxed), 1);
        drop(client);
        timeout(WAIT, server).await.unwrap().unwrap();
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

fn short_idle_client(limit: Duration) -> Client {
    let mut client = Client::new(None).unwrap();
    client.pool = Arc::new(Pool::new(pool::Config {
        idle_timeout: limit,
        ..pool::Config::default()
    }));
    client
}

#[tokio::test]
async fn 提前丢弃响应体会断开且下一次不复用() {
    let client = Client::new(None).unwrap();
    let (listener, addr) = listener().await;
    let accepts = Arc::new(AtomicUsize::new(0));
    let count = accepts.clone();
    let server = tokio::spawn(async move {
        let mut io = BufReader::new(listener.accept().await.unwrap().0);
        count.fetch_add(1, Ordering::Relaxed);
        read_head(&mut io).await;
        io.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\na")
            .await
            .unwrap();
        let mut byte = [0];
        assert_eq!(io.read(&mut byte).await.unwrap(), 0);
        let mut io = BufReader::new(listener.accept().await.unwrap().0);
        count.fetch_add(1, Ordering::Relaxed);
        read_head(&mut io).await;
        io.write_all(OK).await.unwrap();
    });
    let url = format!("http://{addr}/");
    let mut response = client
        .execute(get(&url), RequestOptions::default(), local_policy())
        .await
        .unwrap();
    assert_eq!(response.body.next_chunk().await.unwrap().unwrap(), "a");
    drop(response);
    assert_eq!(
        client
            .execute(get(&url), RequestOptions::default(), local_policy())
            .await
            .unwrap()
            .body
            .collect()
            .await
            .unwrap(),
        "ok"
    );
    timeout(WAIT, server).await.unwrap().unwrap();
    assert_eq!(accepts.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn 空闲过期主动关闭且所有client释放关闭空闲连接() {
    for expire in [true, false] {
        let client = short_idle_client(if expire {
            Duration::from_millis(40)
        } else {
            Duration::from_secs(15)
        });
        let clone = client.clone();
        let (listener, addr) = listener().await;
        let server = tokio::spawn(async move {
            let mut io = BufReader::new(listener.accept().await.unwrap().0);
            read_head(&mut io).await;
            io.write_all(OK).await.unwrap();
            let mut byte = [0];
            assert_eq!(io.read(&mut byte).await.unwrap(), 0);
        });
        client
            .execute(
                get(&format!("http://{addr}/")),
                RequestOptions::default(),
                local_policy(),
            )
            .await
            .unwrap()
            .body
            .collect()
            .await
            .unwrap();
        drop(client);
        let mut server = server;
        if !expire {
            assert!(
                timeout(Duration::from_millis(20), &mut server)
                    .await
                    .is_err()
            );
            drop(clone);
        }
        timeout(Duration::from_millis(500), server)
            .await
            .expect("不发起后续请求也必须主动关闭空闲 socket")
            .unwrap();
    }
}

#[tokio::test]
async fn 响应仍持有时释放client不延长池生命周期() {
    let (listener, addr) = listener().await;
    let server = tokio::spawn(async move {
        let mut io = BufReader::new(listener.accept().await.unwrap().0);
        read_head(&mut io).await;
        io.write_all(OK).await.unwrap();
        let mut byte = [0];
        assert_eq!(io.read(&mut byte).await.unwrap(), 0);
    });
    let client = Client::new(None).unwrap();
    let response = client
        .execute(
            get(&format!("http://{addr}/")),
            RequestOptions::default(),
            local_policy(),
        )
        .await
        .unwrap();
    drop(client);
    assert_eq!(response.body.collect().await.unwrap(), "ok");
    timeout(WAIT, server).await.unwrap().unwrap();
}

#[tokio::test]
async fn 响应connection_close不复用并在读完后关闭() {
    let client = Client::new(None).unwrap();
    let (listener, addr) = listener().await;
    let accepts = Arc::new(AtomicUsize::new(0));
    let count = accepts.clone();
    let server = tokio::spawn(async move {
        for _ in 0..2 {
            let mut io = BufReader::new(listener.accept().await.unwrap().0);
            count.fetch_add(1, Ordering::Relaxed);
            read_head(&mut io).await;
            io.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: keep-alive, Close\r\n\r\nok",
            )
            .await
            .unwrap();
            let mut byte = [0];
            assert_eq!(io.read(&mut byte).await.unwrap(), 0);
        }
    });
    for _ in 0..2 {
        client
            .execute(
                get(&format!("http://{addr}/")),
                RequestOptions::default(),
                local_policy(),
            )
            .await
            .unwrap()
            .body
            .collect()
            .await
            .unwrap();
    }
    timeout(WAIT, server).await.unwrap().unwrap();
    assert_eq!(accepts.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn 允许私网建立的连接不能被仅公网请求取用() {
    let client = Client::new(None).unwrap();
    let (listener, addr) = listener().await;
    let server = tokio::spawn(async move {
        let mut io = BufReader::new(listener.accept().await.unwrap().0);
        read_head(&mut io).await;
        io.write_all(OK).await.unwrap();
        let mut byte = [0];
        assert_eq!(io.read(&mut byte).await.unwrap(), 0);
    });
    let url = format!("http://{addr}/");
    client
        .execute(get(&url), RequestOptions::default(), local_policy())
        .await
        .unwrap()
        .body
        .collect()
        .await
        .unwrap();
    assert!(matches!(
        client
            .execute(
                get(&url),
                RequestOptions::default(),
                RequestPolicy::default()
            )
            .await,
        Err(Error::PrivateAddress)
    ));
    drop(client);
    timeout(WAIT, server).await.unwrap().unwrap();
}

#[tokio::test]
async fn 私网许可与insecure分别隔离且各自仍能复用() {
    for separate_private in [true, false] {
        let (listener, addr) = listener().await;
        let accepts = Arc::new(AtomicUsize::new(0));
        let count = accepts.clone();
        let server = tokio::spawn(async move {
            let mut tasks = Vec::new();
            for _ in 0..2 {
                let mut io = BufReader::new(listener.accept().await.unwrap().0);
                count.fetch_add(1, Ordering::Relaxed);
                tasks.push(tokio::spawn(async move {
                    let connect = read_head(&mut io).await;
                    assert!(connect.starts_with("CONNECT "));
                    io.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                        .await
                        .unwrap();
                    for _ in 0..2 {
                        read_head(&mut io).await;
                        io.write_all(OK).await.unwrap();
                    }
                    let mut byte = [0];
                    assert_eq!(io.read(&mut byte).await.unwrap(), 0);
                }));
            }
            for task in tasks {
                task.await.unwrap();
            }
        });
        let client =
            Client::with_resolver(Some(&format!("http://{addr}")), Arc::new(PublicResolver))
                .unwrap();
        for setting in [false, true, false, true] {
            let options = RequestOptions {
                insecure: !separate_private && setting,
                ..RequestOptions::default()
            };
            let policy = RequestPolicy {
                allow_private: separate_private && setting,
                ..RequestPolicy::default()
            };
            assert_eq!(
                client
                    .execute(get("http://safe.test/"), options, policy)
                    .await
                    .unwrap()
                    .body
                    .collect()
                    .await
                    .unwrap(),
                "ok"
            );
        }
        assert_eq!(accepts.load(Ordering::Relaxed), 2);
        drop(client);
        timeout(WAIT, server).await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn 复用连接已发送但没有响应时get重试而post不重复发送() {
    for method in [Method::GET, Method::HEAD, Method::POST] {
        let retryable = method != Method::POST;
        let client = Client::new(None).unwrap();
        let (listener, addr) = listener().await;
        let accepts = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(AtomicUsize::new(0));
        let count = accepts.clone();
        let sent = requests.clone();
        let server_method = method.clone();
        let server = tokio::spawn(async move {
            let mut io = BufReader::new(listener.accept().await.unwrap().0);
            count.fetch_add(1, Ordering::Relaxed);
            read_head(&mut io).await;
            sent.fetch_add(1, Ordering::Relaxed);
            io.write_all(OK).await.unwrap();
            let head = read_head(&mut io).await;
            sent.fetch_add(1, Ordering::Relaxed);
            assert!(head.starts_with(server_method.as_str()));
            // 在空闲连接被取出到写请求之间关闭的竞态：服务端已读请求但没有响应。
            drop(io);
            if retryable {
                let mut io = BufReader::new(listener.accept().await.unwrap().0);
                count.fetch_add(1, Ordering::Relaxed);
                read_head(&mut io).await;
                sent.fetch_add(1, Ordering::Relaxed);
                io.write_all(if server_method == Method::HEAD {
                    b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"
                } else {
                    OK
                })
                .await
                .unwrap();
            } else {
                assert!(
                    timeout(Duration::from_millis(50), listener.accept())
                        .await
                        .is_err()
                );
            }
        });
        let url = format!("http://{addr}/");
        client
            .execute(get(&url), RequestOptions::default(), local_policy())
            .await
            .unwrap()
            .body
            .collect()
            .await
            .unwrap();
        let result = client
            .execute(
                Request::new(method, url.parse().unwrap()),
                RequestOptions::default(),
                local_policy(),
            )
            .await;
        if retryable {
            result.unwrap().body.collect().await.unwrap();
        } else {
            assert!(matches!(result, Err(Error::Http(_))));
        }
        timeout(WAIT, server).await.unwrap().unwrap();
        assert_eq!(
            accepts.load(Ordering::Relaxed),
            if retryable { 2 } else { 1 }
        );
        assert_eq!(
            requests.load(Ordering::Relaxed),
            if retryable { 3 } else { 2 }
        );
    }
}

#[tokio::test]
async fn 对端关闭空闲连接后get透明恢复() {
    let client = Client::new(None).unwrap();
    let (listener, addr) = listener().await;
    let (close, closed) = oneshot::channel();
    let (done, gone) = oneshot::channel();
    let server = tokio::spawn(async move {
        let mut io = BufReader::new(listener.accept().await.unwrap().0);
        read_head(&mut io).await;
        io.write_all(OK).await.unwrap();
        closed.await.unwrap();
        drop(io);
        done.send(()).unwrap();
        let mut io = BufReader::new(listener.accept().await.unwrap().0);
        read_head(&mut io).await;
        io.write_all(OK).await.unwrap();
    });
    let url = format!("http://{addr}/");
    client
        .execute(get(&url), RequestOptions::default(), local_policy())
        .await
        .unwrap()
        .body
        .collect()
        .await
        .unwrap();
    close.send(()).unwrap();
    gone.await.unwrap();
    assert_eq!(
        client
            .execute(get(&url), RequestOptions::default(), local_policy())
            .await
            .unwrap()
            .body
            .collect()
            .await
            .unwrap(),
        "ok"
    );
    timeout(WAIT, server).await.unwrap().unwrap();
}

#[tokio::test]
async fn 首个地址黑洞时错峰连上第二个且取消黑洞() {
    let (listener, addr) = listener().await;
    let server = tokio::spawn(async move { listener.accept().await.unwrap() });
    let cancelled = Arc::new(AtomicUsize::new(0));
    struct Cancelled(Arc<AtomicUsize>);
    impl Drop for Cancelled {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
    let blackhole = "[::1]:1".parse().unwrap();
    let start = tokio::time::Instant::now();
    let connected =
        transport::staggered(vec![blackhole, addr], Duration::from_millis(25), |target| {
            let cancelled = cancelled.clone();
            async move {
                if target == blackhole {
                    let _guard = Cancelled(cancelled);
                    std::future::pending::<()>().await;
                }
                tokio::net::TcpStream::connect(target).await
            }
        })
        .await
        .unwrap();
    assert!(start.elapsed() < Duration::from_millis(500));
    assert_eq!(connected.peer_addr().unwrap(), addr);
    assert_eq!(cancelled.load(Ordering::Relaxed), 1);
    timeout(WAIT, server).await.unwrap().unwrap();
}

#[test]
fn 多地址保持族内解析顺序并交错协议族() {
    for addrs in [
        [
            "[::1]:1",
            "[::1]:2",
            "127.0.0.1:3",
            "127.0.0.1:4",
            "[::1]:5",
        ],
        [
            "127.0.0.1:1",
            "127.0.0.1:2",
            "[::1]:3",
            "[::1]:4",
            "127.0.0.1:5",
        ],
    ] {
        let addrs: Vec<SocketAddr> = addrs.iter().map(|addr| addr.parse().unwrap()).collect();
        assert_eq!(
            transport::interleave(addrs.clone()),
            vec![addrs[0], addrs[2], addrs[1], addrs[3], addrs[4]]
        );
    }
}

#[tokio::test]
async fn 地址失败立即启动下一条且全部失败报告原因() {
    let calls = Arc::new(AtomicUsize::new(0));
    let start = tokio::time::Instant::now();
    let result = transport::staggered(
        vec![
            "127.0.0.1:1".parse().unwrap(),
            "127.0.0.1:2".parse().unwrap(),
        ],
        Duration::from_secs(1),
        |_| {
            calls.fetch_add(1, Ordering::Relaxed);
            async {
                Err::<(), _>(io::Error::new(
                    io::ErrorKind::ConnectionRefused,
                    "合成拒绝连接",
                ))
            }
        },
    )
    .await
    .unwrap_err();
    assert!(start.elapsed() < Duration::from_millis(500));
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    assert_eq!(result.kind(), io::ErrorKind::ConnectionRefused);
    assert!(result.to_string().contains("全部 2 个地址连接失败"));
    assert!(result.to_string().contains("合成拒绝连接"));
}

struct FailWrite {
    inner: transport::BoxedIo,
    mode: Arc<AtomicUsize>,
}

impl tokio::io::AsyncRead for FailWrite {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl tokio::io::AsyncWrite for FailWrite {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.mode.load(Ordering::Relaxed) {
            1 => Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "合成未发送失败",
            ))),
            2 => match Pin::new(&mut self.inner).poll_write(cx, &buf[..buf.len().min(8)]) {
                Poll::Ready(Ok(_)) => Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "合成部分密文发送后失败",
                ))),
                result => result,
            },
            _ => Pin::new(&mut self.inner).poll_write(cx, buf),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

async fn client_with_write_failure(addr: SocketAddr, mode: Arc<AtomicUsize>) -> Client {
    let client = Client::new(None).unwrap();
    let url: Url = format!("http://{addr}/").parse().unwrap();
    let activity = Arc::new(Activity::default());
    // 同生产路径一样先在底层统计实际写出字节，再模拟 TLS 等缓冲层的错误。
    let io = client
        .connector
        .connect(
            &Target::parse_request(&url).unwrap(),
            false,
            false,
            true,
            activity.clone(),
        )
        .await
        .unwrap();
    let (sender, driver) = http1::handshake(TokioIo::new(ObservedIo::http(
        Box::new(FailWrite { inner: io, mode }),
        activity.clone(),
    )))
    .await
    .unwrap();
    client.pool.put(
        Key::new(&url, RequestOptions::default(), local_policy()),
        Connection {
            sender,
            task: ConnectionTask(tokio::spawn(async move {
                let _ = driver.await;
            })),
            activity,
        },
    );
    client
}

#[tokio::test]
async fn 复用确定未发送时流式post也能恢复且不会重复发送() {
    let (listener, addr) = listener().await;
    let server = tokio::spawn(async move {
        let mut io = BufReader::new(listener.accept().await.unwrap().0);
        read_head(&mut io).await;
        io.write_all(OK).await.unwrap();
        let mut byte = [0];
        assert_eq!(io.read(&mut byte).await.unwrap(), 0);
        let mut io = BufReader::new(listener.accept().await.unwrap().0);
        let head = read_head(&mut io).await;
        assert!(head.starts_with("POST / HTTP/1.1\r\n"));
        let mut body = [0; 17];
        io.read_exact(&mut body).await.unwrap();
        assert_eq!(&body, b"7\r\npayload\r\n0\r\n\r\n");
        io.write_all(OK).await.unwrap();
        assert!(
            timeout(Duration::from_millis(30), listener.accept())
                .await
                .is_err()
        );
    });
    let mode = Arc::new(AtomicUsize::new(0));
    let client = client_with_write_failure(addr, mode.clone()).await;
    let url = format!("http://{addr}/");
    client
        .execute(get(&url), RequestOptions::default(), local_policy())
        .await
        .unwrap()
        .body
        .collect()
        .await
        .unwrap();
    mode.store(1, Ordering::Relaxed);
    let mut request = Request::new(Method::POST, url.parse().unwrap());
    *request.body_mut() = Some(RequestBody::wrap_stream(futures_util::stream::iter([
        Ok::<_, io::Error>(Bytes::from_static(b"payload")),
    ])));
    assert!(request.try_clone().is_none());
    assert_eq!(
        client
            .execute(request, RequestOptions::default(), local_policy())
            .await
            .unwrap()
            .body
            .collect()
            .await
            .unwrap(),
        "ok"
    );
    timeout(WAIT, server).await.unwrap().unwrap();
}

#[tokio::test]
async fn 缓冲层部分写出后返回错误不能误判post未发送() {
    let (listener, addr) = listener().await;
    let server = tokio::spawn(async move {
        let mut io = BufReader::new(listener.accept().await.unwrap().0);
        read_head(&mut io).await;
        io.write_all(OK).await.unwrap();
        let mut partial = Vec::new();
        io.read_to_end(&mut partial).await.unwrap();
        assert!(!partial.is_empty());
        assert!(partial.starts_with(b"POST"));
        assert!(
            timeout(Duration::from_millis(30), listener.accept())
                .await
                .is_err()
        );
    });
    let mode = Arc::new(AtomicUsize::new(0));
    let client = client_with_write_failure(addr, mode.clone()).await;
    let url = format!("http://{addr}/");
    client
        .execute(get(&url), RequestOptions::default(), local_policy())
        .await
        .unwrap()
        .body
        .collect()
        .await
        .unwrap();
    mode.store(2, Ordering::Relaxed);
    assert!(matches!(
        client
            .execute(
                Request::new(Method::POST, url.parse().unwrap()),
                RequestOptions::default(),
                local_policy()
            )
            .await,
        Err(Error::Http(_))
    ));
    timeout(WAIT, server).await.unwrap().unwrap();
}

#[tokio::test]
async fn 未发送流式请求体保留已轮询帧并恢复原顺序() {
    let shared = SharedBody::new(RequestBody::wrap_stream(futures_util::stream::iter([
        Ok::<_, io::Error>(Bytes::from_static(b"one")),
        Ok(Bytes::from_static(b"two")),
    ])));
    let activity = Arc::new(Activity::default());
    let mut first = shared.attempt(activity.clone());
    assert_eq!(
        first.frame().await.unwrap().unwrap().into_data().unwrap(),
        "one"
    );
    drop(first);
    assert!(shared.rewind());
    let mut retry = shared.attempt(activity);
    assert_eq!(
        retry.frame().await.unwrap().unwrap().into_data().unwrap(),
        "one"
    );
    assert_eq!(
        retry.frame().await.unwrap().unwrap().into_data().unwrap(),
        "two"
    );
    assert!(retry.frame().await.is_none());
}

#[tokio::test]
async fn 空闲池每键与全局上限都会主动关闭多余socket() {
    for per_key in [true, false] {
        let (listener, addr) = listener().await;
        let mut client = Client::new(None).unwrap();
        client.pool = Arc::new(Pool::new(pool::Config {
            per_key: if per_key { 1 } else { 2 },
            total: if per_key { 32 } else { 1 },
            ..pool::Config::default()
        }));
        let (closed, mut seen) = tokio::sync::mpsc::unbounded_channel();
        let server = tokio::spawn(async move {
            let mut tasks = Vec::new();
            for _ in 0..2 {
                let mut io = BufReader::new(listener.accept().await.unwrap().0);
                let closed = closed.clone();
                tasks.push(tokio::spawn(async move {
                    read_head(&mut io).await;
                    io.write_all(OK).await.unwrap();
                    let mut byte = [0];
                    assert_eq!(io.read(&mut byte).await.unwrap(), 0);
                    closed.send(()).unwrap();
                }));
            }
            for task in tasks {
                task.await.unwrap();
            }
        });
        let first = client
            .execute(
                get(&format!("http://{addr}/")),
                RequestOptions::default(),
                local_policy(),
            )
            .await
            .unwrap();
        let second = client
            .execute(
                get(&format!("http://{addr}/")),
                RequestOptions {
                    insecure: !per_key,
                    ..RequestOptions::default()
                },
                local_policy(),
            )
            .await
            .unwrap();
        first.body.collect().await.unwrap();
        second.body.collect().await.unwrap();
        timeout(Duration::from_millis(500), seen.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            timeout(Duration::from_millis(20), seen.recv())
                .await
                .is_err()
        );
        drop(client);
        timeout(Duration::from_millis(500), seen.recv())
            .await
            .unwrap()
            .unwrap();
        timeout(WAIT, server).await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn 复用不重新解析且自定义host不影响连接键() {
    let (listener, addr) = listener().await;
    let server = tokio::spawn(async move {
        let mut io = BufReader::new(listener.accept().await.unwrap().0);
        for host in ["changing.test", "override.test"] {
            let head = read_head(&mut io).await.to_ascii_lowercase();
            assert!(head.contains(&format!("host: {host}\r\n")));
            io.write_all(OK).await.unwrap();
        }
    });
    let resolver = Arc::new(FixedResolver {
        address: addr,
        calls: AtomicUsize::new(0),
    });
    let client = Client::with_resolver(None, resolver.clone()).unwrap();
    for custom in [false, true] {
        let mut request = get("http://changing.test/path");
        if custom {
            request
                .headers_mut()
                .insert(header::HOST, HeaderValue::from_static("override.test"));
        }
        client
            .execute(
                request,
                RequestOptions {
                    use_request_host: custom,
                    ..RequestOptions::default()
                },
                local_policy(),
            )
            .await
            .unwrap()
            .body
            .collect()
            .await
            .unwrap();
    }
    assert_eq!(resolver.calls.load(Ordering::Relaxed), 1);
    timeout(WAIT, server).await.unwrap().unwrap();
}

#[tokio::test]
async fn 新连接失败以及get收到部分响应都不重试() {
    for reused in [false, true] {
        let client = Client::new(None).unwrap();
        let (listener, addr) = listener().await;
        let server = tokio::spawn(async move {
            let mut io = BufReader::new(listener.accept().await.unwrap().0);
            if reused {
                read_head(&mut io).await;
                io.write_all(OK).await.unwrap();
            }
            read_head(&mut io).await;
            if reused {
                io.write_all(b"HTTP/1.1 200").await.unwrap();
            }
            drop(io);
            assert!(
                timeout(Duration::from_millis(30), listener.accept())
                    .await
                    .is_err()
            );
        });
        let url = format!("http://{addr}/");
        if reused {
            client
                .execute(get(&url), RequestOptions::default(), local_policy())
                .await
                .unwrap()
                .body
                .collect()
                .await
                .unwrap();
        }
        assert!(matches!(
            client
                .execute(get(&url), RequestOptions::default(), local_policy())
                .await,
            Err(Error::Http(_))
        ));
        timeout(WAIT, server).await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn 复用get的不可克隆请求体已发送后不重试() {
    let client = Client::new(None).unwrap();
    let (listener, addr) = listener().await;
    let server = tokio::spawn(async move {
        let mut io = BufReader::new(listener.accept().await.unwrap().0);
        read_head(&mut io).await;
        io.write_all(OK).await.unwrap();
        read_head(&mut io).await;
        let mut body = [0; 7];
        io.read_exact(&mut body).await.unwrap();
        assert_eq!(&body, b"payload");
        drop(io);
        assert!(
            timeout(Duration::from_millis(30), listener.accept())
                .await
                .is_err()
        );
    });
    let url = format!("http://{addr}/");
    client
        .execute(get(&url), RequestOptions::default(), local_policy())
        .await
        .unwrap()
        .body
        .collect()
        .await
        .unwrap();
    let mut request = get(&url);
    // 仍不可克隆，但给出精确长度；HTTP/1 的 GET 不会为未知长度体自动启用分块。
    *request.body_mut() = Some(RequestBody::wrap(http_body_util::Full::new(
        Bytes::from_static(b"payload"),
    )));
    assert!(request.try_clone().is_none());
    assert!(matches!(
        client
            .execute(request, RequestOptions::default(), local_policy())
            .await,
        Err(Error::Http(_))
    ));
    timeout(WAIT, server).await.unwrap().unwrap();
}

#[tokio::test]
async fn 复用失败重试仍遵守原响应头预算与总期限() {
    for total in [false, true] {
        let client = Client::new(None).unwrap();
        let (listener, addr) = listener().await;
        let server = tokio::spawn(async move {
            let mut io = BufReader::new(listener.accept().await.unwrap().0);
            read_head(&mut io).await;
            io.write_all(OK).await.unwrap();
            read_head(&mut io).await;
            sleep(Duration::from_millis(40)).await;
            drop(io);
            let mut io = BufReader::new(listener.accept().await.unwrap().0);
            read_head(&mut io).await;
            let mut byte = [0];
            tokio::select! {
                result = io.read(&mut byte) => assert_eq!(result.unwrap(), 0),
                () = sleep(Duration::from_millis(45)) => {
                    // 若重试重置了 70 ms 预算，就会错误接受总计约 85 ms 后的响应。
                    io.write_all(OK).await.unwrap();
                }
            }
        });
        let url = format!("http://{addr}/");
        client
            .execute(get(&url), RequestOptions::default(), local_policy())
            .await
            .unwrap()
            .body
            .collect()
            .await
            .unwrap();
        let policy = RequestPolicy {
            total_timeout: total.then_some(Duration::from_millis(70)),
            timeouts: Timeouts {
                response_headers: (!total).then_some(Duration::from_millis(70)),
                ..Timeouts::none()
            },
            ..local_policy()
        };
        let start = tokio::time::Instant::now();
        assert!(
            matches!(client.execute(get(&url), RequestOptions::default(), policy).await,
            Err(Error::Timeout(phase)) if phase == if total { TimeoutPhase::Total } else { TimeoutPhase::ResponseHeaders })
        );
        assert!(start.elapsed() < Duration::from_millis(500));
        timeout(WAIT, server).await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn 超限的固定长度与分块响应即使完整到达也断开不归还() {
    for wire in [
        &b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nover"[..],
        &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nover\r\n0\r\n\r\n"[..],
    ] {
        let client = Client::new(None).unwrap();
        let (listener, addr) = listener().await;
        let server = tokio::spawn(async move {
            let mut io = BufReader::new(listener.accept().await.unwrap().0);
            read_head(&mut io).await;
            io.write_all(wire).await.unwrap();
            let mut byte = [0];
            assert_eq!(io.read(&mut byte).await.unwrap(), 0);
        });
        let result = client
            .execute(
                get(&format!("http://{addr}/")),
                RequestOptions::default(),
                RequestPolicy {
                    max_body_bytes: Some(3),
                    ..local_policy()
                },
            )
            .await;
        let result = match result {
            Ok(response) => response.body.collect().await,
            Err(error) => Err(error),
        };
        assert!(matches!(result, Err(Error::BodyTooLarge(3))));
        timeout(WAIT, server).await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn 独立client即使同代理同目标也不共享连接池() {
    let (listener, addr) = listener().await;
    let accepts = Arc::new(AtomicUsize::new(0));
    let count = accepts.clone();
    let server = tokio::spawn(async move {
        let mut tasks = Vec::new();
        for _ in 0..2 {
            let mut io = BufReader::new(listener.accept().await.unwrap().0);
            count.fetch_add(1, Ordering::Relaxed);
            tasks.push(tokio::spawn(async move {
                read_head(&mut io).await;
                io.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                    .await
                    .unwrap();
                read_head(&mut io).await;
                io.write_all(OK).await.unwrap();
                let mut byte = [0];
                assert_eq!(io.read(&mut byte).await.unwrap(), 0);
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
    });
    let clients: Vec<_> = (0..2)
        .map(|_| {
            Client::with_resolver(Some(&format!("http://{addr}")), Arc::new(PublicResolver))
                .unwrap()
        })
        .collect();
    for client in &clients {
        client
            .execute(
                get("http://safe.test/"),
                RequestOptions::default(),
                RequestPolicy::default(),
            )
            .await
            .unwrap()
            .body
            .collect()
            .await
            .unwrap();
    }
    assert_eq!(accepts.load(Ordering::Relaxed), 2);
    drop(clients);
    timeout(WAIT, server).await.unwrap().unwrap();
}
