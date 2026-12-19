use super::*;
use futures_util::{StreamExt as _, stream};
use http_body_util::BodyExt as _;
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::UnixListener,
    sync::{mpsc, oneshot},
};
use tower::ServiceExt as _;

const TEST_TIMEOUT: Duration = Duration::from_secs(3);
const TEST_PLUGIN: &str = "test-service";
#[tokio::test]
async fn web静态路径只接受_get和_head() {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::for_test(directory.path()).await;
    let proxy = Proxy::new(state.clone());
    for path in ["/web", "/web/", "/web/login"] {
        for method in [
            Method::GET,
            Method::HEAD,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
            Method::TRACE,
            Method::CONNECT,
            Method::from_bytes(b"CUSTOM").unwrap(),
        ] {
            let request = http::Request::builder()
                .method(method.clone())
                .uri(path)
                .body(Body::empty())
                .unwrap();
            let response = dispatch(State(state.clone()), request, proxy.clone()).await;
            let read = matches!(method, Method::GET | Method::HEAD);
            let expected = if !read {
                StatusCode::METHOD_NOT_ALLOWED
            } else if path == "/web" {
                StatusCode::TEMPORARY_REDIRECT
            } else {
                StatusCode::OK
            };
            assert_eq!(response.status(), expected, "{method} {path}");
            if !read {
                assert_eq!(response.headers()[h::ALLOW], "GET, HEAD");
            }
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            if method == Method::GET && path != "/web" {
                assert!(str::from_utf8(&bytes).unwrap().contains("id=\"app\""));
            } else {
                assert!(bytes.is_empty());
            }
        }
    }
}

#[tokio::test]
async fn web原始路径边界不变且未知接口返回_json_404() {
    let directory = tempfile::tempdir().unwrap();
    let app = router(AppState::for_test(directory.path()).await);
    for path in ["/web/api", "/web/api/", "/web/api/unknown"] {
        for method in [Method::GET, Method::POST] {
            let response = app
                .clone()
                .oneshot(
                    http::Request::builder()
                        .method(method.clone())
                        .uri(path)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{method} {path}");
            assert_eq!(response.headers()[h::CONTENT_TYPE], "application/json");
            assert_eq!(response.headers()[h::CACHE_CONTROL], "no-store");
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
                serde_json::json!({"error":{"code":"not_found","message":"接口不存在"}})
            );
        }
    }
    for path in ["/webfoo", "/webhook", "/Web/", "/%77eb/", "/web%2F/api"] {
        let response = app
            .clone()
            .oneshot(
                http::Request::builder()
                    .uri(path)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        assert!(!response.headers().contains_key(h::CONTENT_TYPE), "{path}");
        assert!(
            response
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .is_empty()
        );
    }
}

#[test]
fn mount_order_and_path_segments() {
    let route = |id: &str, segment: &str, root: &str| ServiceRoute {
        id: id.into(),
        segment: segment.into(),
        root_paths: vec![root.into()],
        endpoint: None,
    };
    let routes = [
        route("first", "alpha", "/beta/alias"),
        route("second", "beta", "/rest"),
    ];
    let find = |path| service_match(&routes, path).map(|(entry, mount)| (entry.id.as_str(), mount));
    assert_eq!(find("/beta/alias/x"), Some(("second", "/beta".into())));
    assert_eq!(find("/alpha"), Some(("first", "/alpha".into())));
    assert_eq!(find("/rest"), Some(("second", String::new())));
    assert!(find("/restful").is_none());
    assert!(find("/alphabeta/path").is_none());
    assert!(matches_prefix("/web/api", "/web"));
    assert!(!matches_prefix("/webhook", "/web"));
    assert!(RESERVED_PREFIXES.contains(&"/api/admin"));
    assert!(matches_prefix("/api/admin/diagnostics", "/api/admin"));
    assert!(!matches_prefix("/api/administer", "/api/admin"));
}

#[test]
fn raw_route_preserves_escaping_and_query() {
    for (input, mount, expected) in [
        ("/alpha", "/alpha", "/"),
        ("/alpha?", "/alpha", "/?"),
        ("/alpha/v1", "/alpha", "/_c/v1"),
        ("/alpha/v1/foo?x=+%2F&x=", "/alpha", "/_c/v1/foo?x=+%2F&x="),
        ("/alpha/_c", "/alpha", "/_c/_c"),
        ("/alpha/_c/v1", "/alpha", "/_c/_c/v1"),
        ("/alpha/v10/../%2e//", "/alpha", "/v10/../%2e//"),
        ("/alpha//double", "/alpha", "//double"),
        ("/rest/%2F", "", "/rest/%2F"),
        ("https://example.test/alpha/%2f?a=1", "/alpha", "/%2f?a=1"),
    ] {
        assert_eq!(
            plugin_uri(&input.parse().unwrap(), mount).unwrap(),
            expected
        );
    }
}

#[test]
fn proxy_headers_respect_peer_and_walk_only_trusted_hops() {
    let trusted = ["10.0.0.0/24".parse().unwrap()];
    let peer: IpAddr = "::ffff:10.0.0.2".parse().unwrap();
    let real: IpAddr = "198.51.100.1".parse().unwrap();
    let mut headers = HeaderMap::new();
    headers.append("x-forwarded-for", HeaderValue::from_bytes(b"\xff").unwrap());
    headers.append(
        "x-forwarded-for",
        HeaderValue::from_static("198.51.100.1, 10.0.0.3"),
    );
    headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));
    assert_eq!(client_address(peer, &headers, &trusted), (real, true));
    assert_eq!(
        client_address(peer, &headers, &[]),
        (peer.to_canonical(), false)
    );
    assert_eq!(client_address(real, &headers, &trusted), (real, false));
    headers.append("x-forwarded-proto", HeaderValue::from_static("https"));
    assert_eq!(client_address(peer, &headers, &trusted), (real, false));
    headers.insert(
        "x-forwarded-for",
        HeaderValue::from_static("not-an-ip,10.0.0.3"),
    );
    assert_eq!(
        client_address(peer, &headers, &trusted),
        (peer.to_canonical(), false)
    );
    headers.insert(
        "x-forwarded-for",
        format!("{}198.51.100.1", "10.0.0.3,".repeat(32))
            .parse()
            .unwrap(),
    );
    assert_eq!(
        client_address(peer, &headers, &trusted),
        (peer.to_canonical(), false)
    );
}

#[test]
fn 可信代理协议名ascii大小写兼容但不采信非可信对端() {
    let trusted = ["10.0.0.0/24".parse().unwrap()];
    let peer: IpAddr = "10.0.0.2".parse().unwrap();
    let mut headers = HeaderMap::new();
    for value in ["https", "HTTPS", "HtTpS"] {
        headers.insert("x-forwarded-proto", HeaderValue::from_static(value));
        assert_eq!(client_address(peer, &headers, &trusted), (peer, true));
        assert_eq!(client_address(peer, &headers, &[]), (peer, false));
    }
    for value in ["http", "https,http", " https"] {
        headers.insert("x-forwarded-proto", HeaderValue::from_static(value));
        assert_eq!(client_address(peer, &headers, &trusted), (peer, false));
    }
}

async fn test_proxy(data_dir: &std::path::Path) -> Proxy {
    let mut proxy = Proxy::new(AppState::for_test(data_dir).await);
    proxy.trusted_proxies = Arc::from(["10.0.0.0/24".parse().unwrap()]);
    proxy
}

fn test_socket() -> (tempfile::TempDir, UnixListener, PluginEndpoint) {
    let directory = tempfile::Builder::new()
        .prefix("lx-http-")
        .tempdir_in("/tmp")
        .unwrap();
    let socket = directory.path().join("p.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    (
        directory,
        listener,
        PluginEndpoint::new(socket, "plugin-token".into()).unwrap(),
    )
}

fn request(body: Body) -> Request {
    http::Request::builder()
        .uri("/svc")
        .header(h::HOST, "example.test")
        .body(body)
        .unwrap()
}

#[tokio::test]
async fn connection指定剥离转发头不会丢失可信代理客户端上下文() {
    let (directory, listener, endpoint) = test_socket();
    let proxy = test_proxy(directory.path()).await;
    let requests = proxy.state.requests.clone();
    let plugin = Router::new().fallback(move |request: Request| {
        let requests = requests.clone();
        async move {
            let headers = request.headers();
            assert_eq!(headers[p::CLIENT_IP], "198.51.100.2");
            assert_eq!(headers[p::SECURE], "1");
            assert_eq!(headers[p::ORIGIN], "https://example.test");
            assert!(!headers.contains_key("x-forwarded-for"));
            assert!(!headers.contains_key("x-forwarded-proto"));
            let id = headers[p::REQUEST_ID].to_str().unwrap();
            let context = requests.get(TEST_PLUGIN, id).unwrap();
            assert_eq!(context.client_ip.to_string(), "198.51.100.2");
            assert!(context.secure);
            assert_eq!(context.headers["x-forwarded-proto"], "HTTPS");
            "ok"
        }
    });
    let _server = ConnectionTask(tokio::spawn(async move {
        axum::serve(listener, plugin).await.unwrap();
    }));
    let request = http::Request::builder()
        .uri("/svc")
        .header(h::HOST, "example.test")
        .header(h::CONNECTION, "x-forwarded-for, x-forwarded-proto")
        .header("x-forwarded-for", "198.51.100.2, 10.0.0.3")
        .header("x-forwarded-proto", "HTTPS")
        .body(Body::empty())
        .unwrap();
    let response = proxy
        .forward(
            request,
            "10.0.0.2:1234".parse().unwrap(),
            TEST_PLUGIN,
            "/svc",
            &endpoint,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        axum::body::to_bytes(response.into_body(), 100)
            .await
            .unwrap(),
        "ok"
    );
}

#[tokio::test]
async fn streams_and_rewrites_on_each_side_without_leaking_internal_headers() {
    let (_directory, listener, endpoint) = test_socket();
    let proxy = test_proxy(_directory.path()).await;
    let requests = proxy.state.requests.clone();
    let (upload_seen, mut seen_rx) = mpsc::channel(1);
    let (response_tail, tail_rx) = oneshot::channel();
    let tail_rx = Arc::new(Mutex::new(Some(tail_rx)));
    let plugin = Router::new().fallback(move |request: Request| {
        let upload_seen = upload_seen.clone();
        let tail_rx = tail_rx.lock().unwrap().take().unwrap();
        async move {
            assert_eq!(*request.method(), Method::GET);
            assert_eq!(
                request.uri().path_and_query().unwrap().as_str(),
                "/_c/v1/raw%2Fpath?x=+%2f&x="
            );
            let headers = request.headers();
            assert_eq!(headers[h::HOST], "Example.Test:8443");
            assert_eq!(headers[h::AUTHORIZATION], "Bearer client-credential");
            assert_eq!(headers[p::ORIGIN], "https://Example.Test:8443");
            assert_eq!(headers[p::TOKEN], "plugin-token");
            assert_eq!(headers[p::MOUNT], "/svc");
            assert_eq!(headers[p::CLIENT_IP], "198.51.100.2");
            assert_eq!(headers[p::SECURE], "1");
            for name in [
                "x-lxsc-fake",
                "forwarded",
                "x-forwarded-for",
                "x-forwarded-host",
                "x-forwarded-custom",
                "x-real-ip",
                "x-hop",
                "connection",
                "proxy-authorization",
                "te",
                "trailer",
                "upgrade",
            ] {
                assert!(!headers.contains_key(name), "不应转发 {name}");
            }
            let id = headers[p::REQUEST_ID].to_str().unwrap().to_owned();
            assert_ne!(id, "fake-id");
            let mut body = request.into_body();
            assert_eq!(
                body.frame().await.unwrap().unwrap().into_data().unwrap(),
                "a"
            );
            upload_seen.send(id).await.unwrap();
            assert_eq!(body.collect().await.unwrap().to_bytes(), "b");
            let stream =
                stream::once(async { Ok::<_, io::Error>("c") }).chain(stream::once(async move {
                    tail_rx.await.unwrap();
                    Ok::<_, io::Error>("d")
                }));
            Response::builder()
                .status(StatusCode::PARTIAL_CONTENT)
                .header("connection", "X-Plugin-Hop")
                .header("x-plugin-hop", "remove")
                .header("x-lxsc-private", "remove")
                .header(h::SET_COOKIE, "a=1")
                .header(h::SET_COOKIE, "b=2")
                .body(Body::from_stream(stream))
                .unwrap()
        }
    });
    let server = ConnectionTask(tokio::spawn(async move {
        axum::serve(listener, plugin).await.unwrap();
    }));
    let (upload_tx, upload_rx) = mpsc::channel::<Result<Bytes, io::Error>>(1);
    upload_tx.send(Ok(Bytes::from_static(b"a"))).await.unwrap();
    let body = Body::from_stream(stream::unfold(upload_rx, |mut rx| async move {
        rx.recv().await.map(|bytes| (bytes, rx))
    }));
    let request = http::Request::builder()
        .method(Method::GET)
        .uri("/svc/v1/raw%2Fpath?x=+%2f&x=")
        .header(h::HOST, "Example.Test:8443")
        .header(h::AUTHORIZATION, "Bearer client-credential")
        .header(h::RANGE, "bytes=0-")
        .header(h::IF_RANGE, "\"etag\"")
        .header(p::REQUEST_ID, "fake-id")
        .header(p::TOKEN, "fake-token")
        .header("x-lxsc-fake", "remove")
        .header("forwarded", "for=192.0.2.1")
        .header("x-forwarded-for", "192.0.2.1, 198.51.100.2, 10.0.0.3")
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", "spoofed.test")
        .header("x-forwarded-custom", "remove")
        .header("x-real-ip", "192.0.2.1")
        .header("connection", "X-Hop, upgrade")
        .header("x-hop", "remove")
        .header("upgrade", "websocket")
        .header("te", "trailers")
        .header("trailer", "X-Lxsc-Fake")
        .header("proxy-authorization", "remove")
        .body(body)
        .unwrap();
    let task = tokio::spawn(async move {
        proxy
            .forward(
                request,
                "10.0.0.2:1234".parse().unwrap(),
                TEST_PLUGIN,
                "/svc",
                &endpoint,
            )
            .await
    });
    let id = timeout(TEST_TIMEOUT, seen_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let context = requests.get(TEST_PLUGIN, &id).unwrap();
    assert!(requests.get("other-plugin", &id).is_none());
    assert_eq!(context.method, Method::GET);
    assert_eq!(context.headers[h::RANGE], "bytes=0-");
    assert_eq!(context.headers[h::IF_RANGE], "\"etag\"");
    assert_eq!(context.client_ip.to_string(), "198.51.100.2");
    assert!(context.secure);
    upload_tx.send(Ok(Bytes::from_static(b"b"))).await.unwrap();
    drop(upload_tx);

    let response = timeout(TEST_TIMEOUT, task).await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers().get_all(h::SET_COOKIE).iter().count(), 2);
    for name in [
        "x-lxsc-private",
        "x-plugin-hop",
        "connection",
        "transfer-encoding",
    ] {
        assert!(!response.headers().contains_key(name), "不应返回 {name}");
    }
    let mut body = response.into_body();
    assert_eq!(
        timeout(TEST_TIMEOUT, body.frame())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_data()
            .unwrap(),
        "c"
    );
    assert!(requests.get(TEST_PLUGIN, &id).is_some());
    response_tail.send(()).unwrap();
    assert_eq!(body.collect().await.unwrap().to_bytes(), "d");
    assert!(requests.get(TEST_PLUGIN, &id).is_none());
    drop(server);
}

#[tokio::test]
async fn timeout_aborts_upstream_connection_and_context() {
    let (_directory, listener, endpoint) = test_socket();
    let mut proxy = test_proxy(_directory.path()).await;
    proxy.limits.response_headers = Duration::from_millis(100);
    let plugin = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut received = Vec::new();
        stream.read_to_end(&mut received).await.unwrap();
        String::from_utf8(received).unwrap()
    });
    let result = proxy
        .forward(
            request(Body::empty()),
            "127.0.0.1:1234".parse().unwrap(),
            TEST_PLUGIN,
            "/svc",
            &endpoint,
        )
        .await;
    assert_eq!(result.status(), StatusCode::GATEWAY_TIMEOUT);
    let received = timeout(TEST_TIMEOUT, plugin).await.unwrap().unwrap();
    assert!(received.contains("x-lxsc-request-id:"));
    assert!(proxy.state.requests.live.lock().unwrap().is_empty());
}

#[tokio::test]
async fn unknown_length_upload_is_limited_before_forwarding_more_bytes() {
    let (_directory, listener, endpoint) = test_socket();
    let mut proxy = test_proxy(_directory.path()).await;
    proxy.limits.request_bytes = 4;
    let plugin = Router::new().fallback(|request: Request| async move {
        let _ = request.into_body().collect().await;
        StatusCode::OK
    });
    let _server = ConnectionTask(tokio::spawn(async move {
        axum::serve(listener, plugin).await.unwrap();
    }));
    let body = Body::from_stream(stream::iter([Ok::<_, io::Error>("abc"), Ok("def")]));
    let result = timeout(
        TEST_TIMEOUT,
        proxy.forward(
            request(body),
            "127.0.0.1:1234".parse().unwrap(),
            TEST_PLUGIN,
            "/svc",
            &endpoint,
        ),
    )
    .await
    .unwrap();
    assert_eq!(result.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert!(proxy.state.requests.live.lock().unwrap().is_empty());
}

#[tokio::test]
async fn delivery_discards_the_plugin_body_and_uses_the_501_hook() {
    for header in [p::DELIVER, p::DELIVER_COVER] {
        let (_directory, listener, endpoint) = test_socket();
        let proxy = test_proxy(_directory.path()).await;
        let plugin = Router::new().fallback(move || async move {
            Response::builder()
                .header(header, "ticket")
                .header(
                    p::DELIVER_DISPOSITION,
                    "attachment; filename*=UTF-8''track.mp3",
                )
                .body(Body::from_stream(
                    stream::pending::<Result<Bytes, io::Error>>(),
                ))
                .unwrap()
        });
        let _server = ConnectionTask(tokio::spawn(async move {
            axum::serve(listener, plugin).await.unwrap();
        }));
        let result = timeout(
            TEST_TIMEOUT,
            proxy.forward(
                request(Body::empty()),
                "127.0.0.1:1234".parse().unwrap(),
                TEST_PLUGIN,
                "/svc",
                &endpoint,
            ),
        )
        .await
        .unwrap();
        assert_eq!(result.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(
            result.headers()[h::CONTENT_TYPE],
            "text/plain; charset=utf-8"
        );
        for name in [p::DELIVER, p::DELIVER_COVER, p::DELIVER_DISPOSITION] {
            assert!(!result.headers().contains_key(name));
        }
        assert_eq!(proxy.state.requests.live.lock().unwrap().len(), 1);
        assert_eq!(
            result.into_body().collect().await.unwrap().to_bytes(),
            if header == p::DELIVER_COVER {
                "封面票据无效或已过期"
            } else {
                "音频票据无效、已过期或归属不符"
            }
        );
        assert!(proxy.state.requests.live.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn idle_read_and_write_return_errors() {
    let duration = Duration::from_millis(15);
    let mut body = ForwardBody::new(
        Body::from_stream(stream::pending::<Result<Bytes, io::Error>>()),
        duration,
    );
    assert!(
        timeout(TEST_TIMEOUT, body.frame())
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    let (stream, _blocked_reader) = tokio::io::duplex(1);
    let mut writer = WriteIdle::new(stream, duration);
    let error = timeout(TEST_TIMEOUT, writer.write_all(b"blocked"))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
}
