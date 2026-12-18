//! 网页权限、上传专用正文上限、CSRF 与 secret 默认值脱敏回归。

use super::*;
use axum::body::{Body, Bytes, to_bytes};
use flate2::{Compression, write::GzEncoder};
use http::{HeaderMap, Method, Request as HttpRequest, header};
use serde_json::json;
use tower::ServiceExt as _;

async fn fixture() -> (tempfile::TempDir, AppState, Router) {
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    let state = AppState::for_test(directory.path()).await;
    let app = crate::router::router(state.clone());
    (directory, state, app)
}
async fn call(
    app: &Router,
    method: Method,
    path: &str,
    cookie: Option<&str>,
    content_type: Option<&str>,
    body: Body,
    extra: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Value) {
    let mut request = HttpRequest::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "web.test");
    if let Some(cookie) = cookie {
        request = request.header(header::COOKIE, cookie);
    }
    if let Some(content_type) = content_type {
        request = request.header(header::CONTENT_TYPE, content_type);
    }
    for (name, value) in extra {
        request = request.header(*name, *value);
    }
    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    let value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into()));
    (status, headers, value)
}
async fn login(app: &Router, username: &str, password: &str) -> String {
    let (status, headers, _) = call(
        app,
        Method::POST,
        "/web/api/auth/login",
        None,
        Some("application/json"),
        Body::from(json!({"username": username, "password": password}).to_string()),
        &[("origin", "http://web.test")],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    headers[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .into()
}
fn bytes() -> Vec<u8> {
    let manifest = json!({"id": "web-test", "name": "测试插件", "kind": "service", "version": "1.0.0", "protocol": 1,
        "description": "网页测试", "entry": {"linux-amd64": "bin/plugin", "linux-arm64": "bin/plugin"},
        "service": {"segment": "web-test", "rootPaths": [], "label": "测试"}}).to_string();
    let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    for (name, data) in [
        ("plugin.json", manifest.as_bytes()),
        ("bin/plugin", b"#!/bin/sh\nexit 0\n".as_slice()),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o644);
        header.set_size(data.len() as u64);
        header.set_cksum();
        builder.append_data(&mut header, name, data).unwrap();
    }
    builder.into_inner().unwrap().finish().unwrap()
}
fn assert_error(response: &(StatusCode, HeaderMap, Value), status: StatusCode, code: &str) {
    assert_eq!(response.0, status, "{}", response.2);
    assert_eq!(response.2["error"]["code"], code);
    assert_eq!(response.1[header::CACHE_CONTROL], "no-store");
}

#[tokio::test]
async fn 服务接入信息供普通用户读取而全部管理路径要求管理员() {
    let (_directory, state, app) = fixture().await;
    state
        .auth
        .create_user(
            "listener".into(),
            "listener-password".into(),
            false,
            lxsc_proto::Quality::K320,
        )
        .await
        .unwrap();
    let cookie = login(&app, "listener", "listener-password").await;
    let response = call(
        &app,
        Method::GET,
        "/web/api/plugins/services",
        Some(&cookie),
        None,
        Body::empty(),
        &[],
    )
    .await;
    assert_eq!(response.0, StatusCode::OK);
    assert_eq!(response.2, json!({"installedCount": 0, "items": []}));
    for path in [
        "/web/api/plugins",
        "/web/api/plugins/index",
        "/web/api/plugins/web-test",
    ] {
        assert_error(
            &call(
                &app,
                Method::GET,
                path,
                Some(&cookie),
                None,
                Body::empty(),
                &[],
            )
            .await,
            StatusCode::FORBIDDEN,
            "forbidden",
        );
        assert_error(
            &call(&app, Method::GET, path, None, None, Body::empty(), &[]).await,
            StatusCode::UNAUTHORIZED,
            "unauthorized",
        );
    }
    let admin = login(&app, "admin", "test-admin-password").await;
    let invalid = call(
        &app,
        Method::DELETE,
        "/web/api/plugins/web-test?clearStorage=maybe",
        Some(&admin),
        Some("application/json"),
        Body::empty(),
        &[],
    )
    .await;
    assert_error(&invalid, StatusCode::BAD_REQUEST, "bad_request");
    state.plugin_store.shutdown().await;
}
#[tokio::test]
async fn 二进制上传仍要求同源并且不放宽其他写接口类型() {
    let (_directory, state, app) = fixture().await;
    let admin = login(&app, "admin", "test-admin-password").await;
    for extra in [
        [("origin", "https://evil.invalid")],
        [("sec-fetch-site", "cross-site")],
    ] {
        let response = call(
            &app,
            Method::POST,
            "/web/api/plugins/install/upload/preview",
            Some(&admin),
            Some("application/gzip"),
            Body::from(bytes()),
            &extra,
        )
        .await;
        assert_error(&response, StatusCode::FORBIDDEN, "forbidden");
    }
    let response = call(
        &app,
        Method::PUT,
        "/web/api/plugins/web-test/settings",
        Some(&admin),
        Some("application/octet-stream"),
        Body::from("{}"),
        &[],
    )
    .await;
    assert_error(&response, StatusCode::BAD_REQUEST, "bad_request");
    let response = call(
        &app,
        Method::POST,
        "/web/api/plugins/install/upload/preview",
        Some(&admin),
        Some("application/gzip"),
        Body::from(bytes()),
        &[
            ("origin", "http://web.test"),
            ("sec-fetch-site", "same-origin"),
        ],
    )
    .await;
    assert_eq!(response.0, StatusCode::OK, "{}", response.2);
    assert!(response.2["confirmToken"].is_string());
    assert!(
        state.supervisor.list().is_empty(),
        "预检不能提前注册或启动插件"
    );
    assert!(state.db.plugins().await.unwrap().is_empty());
    state.plugin_store.shutdown().await;
}
#[tokio::test]
async fn 上传路由能接收超过全局二兆的正文而json上限保持不变() {
    let (_directory, state, app) = fixture().await;
    let admin = login(&app, "admin", "test-admin-password").await;
    let response = call(
        &app,
        Method::POST,
        "/web/api/plugins/install/upload/preview",
        Some(&admin),
        Some("application/octet-stream"),
        Body::from(vec![0_u8; 2 * 1024 * 1024 + 1]),
        &[],
    )
    .await;
    // 接收成功后由归档校验拒绝，不是全局 2 MiB 正文上限误拦截。
    assert_error(&response, StatusCode::BAD_REQUEST, "bad_request");
    let response = call(
        &app,
        Method::POST,
        "/web/api/plugins/install/url/preview",
        Some(&admin),
        Some("application/json"),
        Body::from(json!({"url": "x".repeat(2 * 1024 * 1024)}).to_string()),
        &[],
    )
    .await;
    assert_error(&response, StatusCode::PAYLOAD_TOO_LARGE, "limit_exceeded");
    state.plugin_store.shutdown().await;
}
#[tokio::test]
async fn 无contentlength的上传流也受到一百二十八兆上限保护() {
    let (_directory, state, app) = fixture().await;
    let admin = login(&app, "admin", "test-admin-password").await;
    let chunk = Bytes::from(vec![0_u8; 1024 * 1024]);
    let stream =
        futures_util::stream::iter((0..129).map(move |_| Ok::<_, std::io::Error>(chunk.clone())));
    let response = call(
        &app,
        Method::POST,
        "/web/api/plugins/install/upload/preview",
        Some(&admin),
        Some("application/gzip"),
        Body::from_stream(stream),
        &[],
    )
    .await;
    assert_error(&response, StatusCode::PAYLOAD_TOO_LARGE, "limit_exceeded");
    assert_eq!(
        std::fs::read_dir(state.config.data_dir.join("plugins/.staging"))
            .unwrap()
            .count(),
        0
    );
    state.plugin_store.shutdown().await;
}
#[tokio::test]
async fn 退出时拒绝全部管理写入但仍允许读取接入说明() {
    let (_directory, state, app) = fixture().await;
    let admin = login(&app, "admin", "test-admin-password").await;
    state.plugin_store.shutdown().await;
    for (method, path, body) in [
        (Method::POST, "/web/api/plugins/web-test/enable", json!({})),
        (
            Method::PUT,
            "/web/api/plugins/web-test/mount",
            json!({"segment": "test", "rootMount": false}),
        ),
        (
            Method::PUT,
            "/web/api/plugins/web-test/settings",
            json!({"settings": {}}),
        ),
    ] {
        let response = call(
            &app,
            method,
            path,
            Some(&admin),
            Some("application/json"),
            Body::from(body.to_string()),
            &[],
        )
        .await;
        assert_error(&response, StatusCode::SERVICE_UNAVAILABLE, "unavailable");
    }
    let response = call(
        &app,
        Method::GET,
        "/web/api/plugins/services",
        Some(&admin),
        None,
        Body::empty(),
        &[],
    )
    .await;
    assert_eq!(response.0, StatusCode::OK);
}

#[tokio::test]
async fn 合法标识index与services可通过显式别名读取和卸载() {
    let (directory, state, app) = fixture().await;
    let admin = login(&app, "admin", "test-admin-password").await;
    for id in ["index", "services"] {
        let manifest: Manifest = serde_json::from_value(json!({
            "id": id, "name": "同名路径插件", "version": "1.0.0", "kind": "service", "protocol": 1,
            "description": "路径别名测试", "entry": {"linux-amd64": "bin/plugin"},
            "service": {"segment": id, "rootPaths": [], "label": "测试"}
        }))
        .unwrap();
        let path = directory.path().join("plugins/services").join(id);
        std::fs::create_dir(&path).unwrap();
        std::fs::write(
            path.join("plugin.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        state
            .db
            .upsert_plugin(&PluginRecord {
                id: id.into(),
                kind: PluginKind::Service,
                version: "1.0.0".into(),
                enabled: false,
                origin: "local".into(),
                origin_url: None,
                segment: Some(id.into()),
                root_mount: false,
                settings: Settings::new(),
                installed_at: 1,
                updated_at: 1,
            })
            .await
            .unwrap();
        let response = call(
            &app,
            Method::GET,
            &format!("/web/api/plugins/installed/{id}"),
            Some(&admin),
            None,
            Body::empty(),
            &[],
        )
        .await;
        assert_eq!(response.0, StatusCode::OK);
        assert_eq!(response.2["plugin"]["id"], id);
        let response = call(
            &app,
            Method::DELETE,
            &format!("/web/api/plugins/installed/{id}"),
            Some(&admin),
            Some("application/json"),
            Body::empty(),
            &[],
        )
        .await;
        assert_eq!(response.0, StatusCode::NO_CONTENT);
        assert!(!path.exists());
    }
    state.plugin_store.shutdown().await;
}

#[test]
fn 清单设置和音源字段中的secret默认值不会被元数据返回() {
    let manifest: Manifest = serde_json::from_value(json!({"id": "web-test", "name": "测试", "kind": "source", "version": "1.0.0", "protocol": 1,
        "description": "测试", "entry": {"linux-amd64": "bin/plugin"},
        "settings": [{"key": "key", "label": "密钥", "type": "secret", "required": false, "default": "schema-private"}],
        "source": {"role": "normal", "instances": "single", "instance": {"payload": null, "fields": [{"key": "key", "label": "密钥", "type": "secret", "required": false, "default": "source-private"}]}}})).unwrap();
    let public = public_manifest(manifest);
    let text = serde_json::to_string(&public).unwrap();
    assert!(!text.contains("schema-private"));
    assert!(!text.contains("source-private"));
    assert!(public.settings[0].default.is_null());
}
