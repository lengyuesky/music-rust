use std::{
    net::Ipv4Addr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use reqwest::{Method, Request};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::timeout,
};

use super::*;
use crate::AppState;
use serde_json::json;

#[tokio::test]
async fn 出站默认拒绝内网且运行时设置即时生效() {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::for_test(directory.path()).await;
    let client = state.outbound.clone();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let get = || Request::new(Method::GET, url.parse().unwrap());
    assert!(matches!(
        client.execute(get(), RequestOptions::default()).await,
        Err(OutboundError::Network(lxsc_outbound::Error::PrivateAddress))
    ));
    state
        .settings
        .update(
            json!({"networkAllowPrivate": true})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await
        .unwrap();
    assert!(matches!(
        client
            .execute(
                get(),
                RequestOptions {
                    public_only: true,
                    ..RequestOptions::default()
                }
            )
            .await,
        Err(OutboundError::Network(lxsc_outbound::Error::PrivateAddress))
    ));
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut head = [0; 2048];
        assert!(stream.read(&mut head).await.unwrap() > 0);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
            .await
            .unwrap();
    });
    assert_eq!(
        client
            .execute(
                get(),
                RequestOptions {
                    max_body_bytes: Some(3),
                    ..RequestOptions::default()
                }
            )
            .await
            .unwrap()
            .body
            .collect()
            .await
            .unwrap(),
        "ok"
    );
    server.await.unwrap();
    assert!(
        state
            .settings
            .update(
                json!({"networkAllowPrivate": "true"})
                    .as_object()
                    .unwrap()
                    .clone()
            )
            .await
            .is_err()
    );
    assert!(state.settings.snapshot().network_allow_private);
    state
        .settings
        .update(
            json!({"networkAllowPrivate": false})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await
        .unwrap();
    assert!(matches!(
        client.execute(get(), RequestOptions::default()).await,
        Err(OutboundError::Network(lxsc_outbound::Error::PrivateAddress))
    ));
}

#[tokio::test]
async fn 出站无效代理不降级直连() {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::for_test(directory.path()).await;
    let config = Config {
        proxy: Some("http://127.0.0.1/path".into()),
        ..Config::default()
    };
    let client = OutboundClient::new(&config, state.settings.clone());
    assert!(matches!(
        client
            .execute(
                Request::new(Method::GET, "http://1.1.1.1/".parse().unwrap()),
                RequestOptions::default()
            )
            .await,
        Err(OutboundError::Network(lxsc_outbound::Error::InvalidConfig(
            _
        )))
    ));
}

#[tokio::test]
async fn 宿主出站能表达有总时限和体上限的下载() {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::for_test(directory.path()).await;
    state
        .settings
        .update(
            json!({"networkAllowPrivate": true})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await
        .unwrap();
    let client = state.outbound.clone();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut head = [0; 2048];
        let n = stream.read(&mut head).await.unwrap();
        assert!(String::from_utf8_lossy(&head[..n]).contains("x-download: index\r\n"));
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\na",
            )
            .await
            .unwrap();
        assert_eq!(stream.read(&mut head).await.unwrap(), 0);
    });
    let mut request = Request::new(Method::GET, url.parse().unwrap());
    request.headers_mut().insert(
        "x-download",
        reqwest::header::HeaderValue::from_static("index"),
    );
    let response = client
        .execute(
            request,
            RequestOptions {
                max_body_bytes: Some(256 * 1024),
                total_timeout: Some(Duration::from_millis(30)),
                ..RequestOptions::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(response.status, reqwest::StatusCode::OK);
    assert_eq!(
        response.headers[reqwest::header::CONTENT_TYPE],
        "application/json"
    );
    assert!(matches!(
        response.body.collect().await,
        Err(lxsc_outbound::Error::Timeout(
            lxsc_outbound::TimeoutPhase::Total
        ))
    ));
    timeout(Duration::from_secs(1), server)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn 歌词公网作用域不受并发开启私网放宽且私网作用域仍受实时关闭约束() {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::for_test(directory.path()).await;
    let client = state.outbound.clone();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url = format!("http://{}/lyrics", listener.local_addr().unwrap());
    let requests = Arc::new(AtomicUsize::new(0));
    let server = tokio::spawn({
        let requests = requests.clone();
        async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut head = [0; 2048];
                assert!(stream.read(&mut head).await.unwrap() > 0);
                requests.fetch_add(1, Ordering::SeqCst);
                stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                    .await
                    .unwrap();
            }
        }
    });
    assert!(matches!(
        client.get_scoped(&url, HeaderMap::new(), true).await,
        Err(error) if error.code == ErrorCode::Upstream
    ));
    state
        .settings
        .update(
            json!({"networkAllowPrivate": true})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await
        .unwrap();
    // 模拟生成 public 指纹后、实际发送前并发开启设置；原任务仍不能请求私网。
    assert!(matches!(
        client.get_scoped(&url, HeaderMap::new(), false).await,
        Err(error) if error.code == ErrorCode::Upstream
    ));
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    let normal = client.get(&url, HeaderMap::new()).await.unwrap().unwrap();
    assert_eq!(normal.body.as_slice(), b"ok");
    let private = client
        .get_scoped(&url, HeaderMap::new(), true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(private.body.as_slice(), b"ok");
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    state
        .settings
        .update(
            json!({"networkAllowPrivate": false})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await
        .unwrap();
    // private 作用域只是允许按实时策略放宽，不会覆盖管理员刚关闭的设置。
    assert!(matches!(
        client.get_scoped(&url, HeaderMap::new(), true).await,
        Err(error) if error.code == ErrorCode::Upstream
    ));
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    server.abort();
    let _ = server.await;
}
