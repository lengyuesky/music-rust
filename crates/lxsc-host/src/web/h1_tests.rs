use super::*;
use axum::body::{Body, to_bytes};
use http::{HeaderMap, Request};
use lxsc_proto::Quality;
use serde_json::{Value, json};
use tower::ServiceExt as _;

async fn fixture() -> (tempfile::TempDir, AppState, Router) {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::for_test(directory.path()).await;
    let app = crate::router::router(state.clone());
    (directory, state, app)
}

async fn call(
    app: &Router,
    method: Method,
    path: &str,
    cookie: Option<&str>,
    body: Option<Value>,
    extra: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "web.test");
    if let Some(cookie) = cookie {
        builder = builder.header(header::COOKIE, cookie);
    }
    if body.is_some() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    for (key, value) in extra {
        builder = builder.header(*key, *value);
    }
    let response = app
        .clone()
        .oneshot(
            builder
                .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = to_bytes(response.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    let value = serde_json::from_slice(&body)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&body).into()));
    (status, headers, value)
}

async fn login(app: &Router, username: &str, password: &str) -> String {
    let (status, headers, _) = call(
        app,
        Method::POST,
        "/web/api/auth/login",
        None,
        Some(json!({"username": username, "password": password})),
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
        .to_owned()
}

fn assert_error(response: &(StatusCode, HeaderMap, Value), status: StatusCode, code: &str) {
    assert_eq!(response.0, status, "{}", response.2);
    assert_eq!(response.2["error"]["code"], code);
    assert!(response.2["error"]["message"].is_string());
    assert_eq!(response.1[header::CACHE_CONTROL], "no-store");
}

#[tokio::test]
async fn 登录受保护接口和幂等登出遵循_cookie属性() {
    let (_dir, _state, app) = fixture().await;
    assert_error(
        &call(&app, Method::GET, "/web/api/auth/me", None, None, &[]).await,
        StatusCode::UNAUTHORIZED,
        "unauthorized",
    );
    let reply = call(
        &app,
        Method::POST,
        "/web/api/auth/login",
        None,
        Some(json!({"username": "admin", "password": "test-admin-password"})),
        &[],
    )
    .await;
    assert_eq!(reply.0, StatusCode::OK);
    let header = reply.1[header::SET_COOKIE].to_str().unwrap();
    assert!(header.contains("HttpOnly"));
    assert!(header.contains("SameSite=Lax"));
    assert!(header.contains("Path=/"));
    assert!(header.contains("Max-Age=604800"));
    assert!(!header.contains("Secure"));
    let cookie = header.split(';').next().unwrap();
    let me = call(
        &app,
        Method::GET,
        "/web/api/auth/me",
        Some(cookie),
        None,
        &[],
    )
    .await;
    assert_eq!(me.2["user"]["name"], "admin");
    assert!(!me.2.to_string().contains("password"));
    let logout = call(
        &app,
        Method::POST,
        "/web/api/auth/logout",
        Some(cookie),
        Some(json!({})),
        &[],
    )
    .await;
    assert_eq!(logout.0, StatusCode::OK);
    assert!(
        logout.1[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .contains("Max-Age=0")
    );
    assert_error(
        &call(
            &app,
            Method::GET,
            "/web/api/auth/me",
            Some(cookie),
            None,
            &[],
        )
        .await,
        StatusCode::UNAUTHORIZED,
        "unauthorized",
    );
    assert_eq!(
        call(
            &app,
            Method::POST,
            "/web/api/auth/logout",
            None,
            Some(json!({})),
            &[]
        )
        .await
        .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn csrf防护拒绝跨源同站点表单和重复_origin且允许无_origin客户端() {
    let (_dir, _state, app) = fixture().await;
    let cookie = login(&app, "admin", "test-admin-password").await;
    for headers in [
        vec![("origin", "https://evil.test")],
        vec![("origin", "null")],
        vec![("sec-fetch-site", "cross-site")],
        vec![("sec-fetch-site", "same-site")],
        vec![("origin", "http://web.test"), ("origin", "http://web.test")],
    ] {
        assert_error(
            &call(
                &app,
                Method::PUT,
                "/web/api/settings",
                Some(&cookie),
                Some(json!({"searchLimit": 30})),
                &headers,
            )
            .await,
            StatusCode::FORBIDDEN,
            "forbidden",
        );
    }
    assert_error(
        &call(
            &app,
            Method::PUT,
            "/web/api/settings",
            Some(&cookie),
            None,
            &[("content-type", "application/x-www-form-urlencoded")],
        )
        .await,
        StatusCode::BAD_REQUEST,
        "bad_request",
    );
    let updated = call(
        &app,
        Method::PUT,
        "/web/api/settings",
        Some(&cookie),
        Some(json!({"searchLimit": 30})),
        &[],
    )
    .await;
    assert_eq!(updated.0, StatusCode::OK);
    assert_eq!(updated.2["settings"]["searchLimit"], 30);
    assert!(
        updated.2["configured"]
            .as_array()
            .unwrap()
            .iter()
            .any(|key| key == "searchLimit")
    );
    assert_error(
        &call(
            &app,
            Method::POST,
            "/web/api/auth/login",
            None,
            Some(json!({"username": "admin", "password": "test-admin-password"})),
            &[("origin", "https://evil.test")],
        )
        .await,
        StatusCode::FORBIDDEN,
        "forbidden",
    );
}

#[tokio::test]
async fn 提取器不能被正文冒充且普通用户只能修改自己的音质() {
    let (_dir, state, app) = fixture().await;
    let user = state
        .auth
        .create_user(
            "alice".into(),
            "alice-password".into(),
            false,
            Quality::K128,
        )
        .await
        .unwrap();
    let cookie = login(&app, "alice", "alice-password").await;
    for path in ["/web/api/users", "/web/api/settings"] {
        assert_error(
            &call(&app, Method::GET, path, Some(&cookie), None, &[]).await,
            StatusCode::FORBIDDEN,
            "forbidden",
        );
    }
    assert_error(
        &call(
            &app,
            Method::POST,
            "/web/api/users",
            Some(&cookie),
            Some(json!({"name": "root", "password": "root-password", "isAdmin": true})),
            &[],
        )
        .await,
        StatusCode::FORBIDDEN,
        "forbidden",
    );
    let quality = call(
        &app,
        Method::PUT,
        "/web/api/settings/quality",
        Some(&cookie),
        Some(json!({"quality": "hires"})),
        &[],
    )
    .await;
    assert_eq!(quality.0, StatusCode::OK);
    assert_eq!(quality.2["user"]["quality"], "flac24bit");
    assert_eq!(
        state.auth.user(user.id).await.unwrap().quality,
        Quality::Flac24bit
    );
    assert_error(
        &call(
            &app,
            Method::PUT,
            "/web/api/settings/quality",
            Some(&cookie),
            Some(json!({"quality": "flac", "userId": 1})),
            &[],
        )
        .await,
        StatusCode::BAD_REQUEST,
        "bad_request",
    );
    assert_eq!(state.auth.user(1).await.unwrap().quality, Quality::K320);
}

#[tokio::test]
async fn 用户创建取运行时默认音质且更新缺省字段不取消管理员() {
    let (_dir, _state, app) = fixture().await;
    let cookie = login(&app, "admin", "test-admin-password").await;
    assert_eq!(
        call(
            &app,
            Method::PUT,
            "/web/api/settings",
            Some(&cookie),
            Some(json!({"defaultQuality": "dolby"})),
            &[]
        )
        .await
        .0,
        StatusCode::OK
    );
    let created = call(
        &app,
        Method::POST,
        "/web/api/users",
        Some(&cookie),
        Some(json!({"name": "editor", "password": "editor-password", "isAdmin": true})),
        &[],
    )
    .await;
    assert_eq!(created.0, StatusCode::CREATED);
    assert_eq!(created.2["user"]["quality"], "dolby");
    let id = created.2["user"]["id"].as_i64().unwrap();
    let changed = call(
        &app,
        Method::PUT,
        &format!("/web/api/users/{id}"),
        Some(&cookie),
        Some(json!({"name": "renamed"})),
        &[],
    )
    .await;
    assert_eq!(changed.0, StatusCode::OK);
    assert_eq!(changed.2["user"]["isAdmin"], true);
    assert_error(
        &call(
            &app,
            Method::PUT,
            "/web/api/users/1",
            Some(&cookie),
            Some(json!({"isAdmin": false})),
            &[],
        )
        .await,
        StatusCode::BAD_REQUEST,
        "bad_request",
    );
    assert_error(
        &call(
            &app,
            Method::DELETE,
            "/web/api/users/1",
            Some(&cookie),
            Some(json!({})),
            &[],
        )
        .await,
        StatusCode::BAD_REQUEST,
        "bad_request",
    );
    assert_eq!(
        call(
            &app,
            Method::DELETE,
            &format!("/web/api/users/{id}"),
            Some(&cookie),
            Some(json!({})),
            &[]
        )
        .await
        .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn api_key明文只在创建返回一次且其他用户不能撤销() {
    let (_dir, state, app) = fixture().await;
    state
        .auth
        .create_user(
            "alice".into(),
            "alice-password".into(),
            false,
            Quality::K320,
        )
        .await
        .unwrap();
    let alice = login(&app, "alice", "alice-password").await;
    let admin = login(&app, "admin", "test-admin-password").await;
    let created = call(
        &app,
        Method::POST,
        "/web/api/users/me/api-keys",
        Some(&alice),
        Some(json!({"label": "手机", "days": 1})),
        &[],
    )
    .await;
    assert_eq!(created.0, StatusCode::CREATED);
    let key = created.2["apiKey"].as_str().unwrap();
    assert!(key.starts_with("lxsc_"));
    let id = created.2["key"]["id"].as_i64().unwrap();
    let listed = call(
        &app,
        Method::GET,
        "/web/api/users/me/api-keys",
        Some(&alice),
        None,
        &[],
    )
    .await;
    assert_eq!(listed.2["total"], 1);
    assert!(!listed.2.to_string().contains(key));
    assert!(!listed.2.to_string().contains("keyHash"));
    let path = format!("/web/api/users/me/api-keys/{id}");
    assert_error(
        &call(
            &app,
            Method::DELETE,
            &path,
            Some(&admin),
            Some(json!({})),
            &[],
        )
        .await,
        StatusCode::NOT_FOUND,
        "not_found",
    );
    assert_eq!(
        call(
            &app,
            Method::DELETE,
            &path,
            Some(&alice),
            Some(json!({})),
            &[]
        )
        .await
        .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn 改自己的口令要求当前口令且所有会话与旧凭据失效() {
    let (_dir, _state, app) = fixture().await;
    let first = login(&app, "admin", "test-admin-password").await;
    let second = login(&app, "admin", "test-admin-password").await;
    let previous = call(
        &app,
        Method::GET,
        "/web/api/auth/me",
        Some(&first),
        None,
        &[],
    )
    .await
    .2;
    assert_error(
        &call(
            &app,
            Method::PUT,
            "/web/api/auth/password",
            Some(&first),
            Some(json!({"currentPassword": "wrong", "newPassword": "new-password"})),
            &[],
        )
        .await,
        StatusCode::BAD_REQUEST,
        "wrong_credentials",
    );
    assert_error(
        &call(
            &app,
            Method::PUT,
            "/web/api/auth/password?password=must-not-accept",
            Some(&first),
            Some(json!({"currentPassword": "test-admin-password", "newPassword": "new-password"})),
            &[],
        )
        .await,
        StatusCode::BAD_REQUEST,
        "bad_request",
    );
    let changed = call(
        &app,
        Method::PUT,
        "/web/api/auth/password",
        Some(&first),
        Some(json!({"currentPassword": "test-admin-password", "newPassword": "new-password"})),
        &[],
    )
    .await;
    assert_eq!(changed.0, StatusCode::OK);
    for cookie in [&first, &second] {
        assert_error(
            &call(
                &app,
                Method::GET,
                "/web/api/auth/me",
                Some(cookie),
                None,
                &[],
            )
            .await,
            StatusCode::UNAUTHORIZED,
            "unauthorized",
        );
    }
    let current = login(&app, "admin", "new-password").await;
    let me = call(
        &app,
        Method::GET,
        "/web/api/auth/me",
        Some(&current),
        None,
        &[],
    )
    .await
    .2;
    assert_ne!(
        previous["user"]["credentialVersion"],
        me["user"]["credentialVersion"]
    );
}

#[tokio::test]
async fn 会话降级后管理员接口即时拒绝且重置口令撤销该用户会话() {
    let (_dir, state, app) = fixture().await;
    let user = state
        .auth
        .create_user(
            "editor".into(),
            "editor-password".into(),
            true,
            Quality::K320,
        )
        .await
        .unwrap();
    let editor = login(&app, "editor", "editor-password").await;
    let admin = login(&app, "admin", "test-admin-password").await;
    assert_eq!(
        call(
            &app,
            Method::PUT,
            &format!("/web/api/users/{}", user.id),
            Some(&admin),
            Some(json!({"isAdmin": false})),
            &[]
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_error(
        &call(
            &app,
            Method::GET,
            "/web/api/settings",
            Some(&editor),
            None,
            &[],
        )
        .await,
        StatusCode::FORBIDDEN,
        "forbidden",
    );
    assert_eq!(
        call(
            &app,
            Method::PUT,
            &format!("/web/api/users/{}/password", user.id),
            Some(&admin),
            Some(json!({"password": "reset-password"})),
            &[]
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_error(
        &call(
            &app,
            Method::GET,
            "/web/api/auth/me",
            Some(&editor),
            None,
            &[],
        )
        .await,
        StatusCode::UNAUTHORIZED,
        "unauthorized",
    );
}

#[tokio::test]
async fn 分页路径与_json错误均使用统一错误格式() {
    let (_dir, state, app) = fixture().await;
    state
        .auth
        .create_user(
            "alice".into(),
            "alice-password".into(),
            false,
            Quality::K320,
        )
        .await
        .unwrap();
    let cookie = login(&app, "admin", "test-admin-password").await;
    let page = call(
        &app,
        Method::GET,
        "/web/api/users?page=1&limit=1",
        Some(&cookie),
        None,
        &[],
    )
    .await;
    assert_eq!(page.2["total"], 2);
    assert_eq!(page.2["hasMore"], true);
    assert_eq!(page.2["items"][0]["id"], 1);
    let page = call(
        &app,
        Method::GET,
        "/web/api/users?page=99&limit=1",
        Some(&cookie),
        None,
        &[],
    )
    .await;
    assert_eq!(page.2["items"], json!([]));
    assert_eq!(page.2["hasMore"], false);
    for query in [
        "page=0",
        "limit=201",
        "page=oops",
        "page=9999999999999999999999999999",
        "limit=-1",
    ] {
        assert_error(
            &call(
                &app,
                Method::GET,
                &format!("/web/api/users?{query}"),
                Some(&cookie),
                None,
                &[],
            )
            .await,
            StatusCode::BAD_REQUEST,
            "bad_request",
        );
    }
    assert_error(
        &call(
            &app,
            Method::PUT,
            "/web/api/users/not-an-id",
            Some(&cookie),
            Some(json!({})),
            &[],
        )
        .await,
        StatusCode::BAD_REQUEST,
        "bad_request",
    );
    assert_error(
        &call(
            &app,
            Method::PUT,
            "/web/api/settings",
            Some(&cookie),
            Some(json!(null)),
            &[],
        )
        .await,
        StatusCode::BAD_REQUEST,
        "bad_request",
    );
    assert_error(
        &call(
            &app,
            Method::POST,
            "/web/api/auth/me",
            Some(&cookie),
            Some(json!({})),
            &[],
        )
        .await,
        StatusCode::METHOD_NOT_ALLOWED,
        "bad_request",
    );
}

#[tokio::test]
async fn 网页登录共享账号限频并在响应中带重试时间() {
    let (_dir, state, app) = fixture().await;
    for _ in 0..20 {
        let request = lxsc_proto::host::AuthVerifyRequest::Password {
            username: "admin".into(),
            password: "wrong".into(),
        };
        assert!(state.auth.verify(&request, None).await.is_err());
    }
    let response = call(
        &app,
        Method::POST,
        "/web/api/auth/login",
        None,
        Some(json!({"username": "admin", "password": "test-admin-password"})),
        &[],
    )
    .await;
    assert_error(&response, StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    assert!(response.2["error"]["retryAfterMs"].as_u64().unwrap() > 0);
    assert!(response.1.contains_key(header::RETRY_AFTER));
}

#[tokio::test]
async fn 数据库统计仅管理员可读并返回两组连接池指标() {
    let (_dir, state, app) = fixture().await;
    let user = state
        .auth
        .create_user(
            "listener".into(),
            "listener-password".into(),
            false,
            Quality::K320,
        )
        .await
        .unwrap();
    let _ = user;
    assert_error(
        &call(&app, Method::GET, "/web/api/stats/db", None, None, &[]).await,
        StatusCode::UNAUTHORIZED,
        "unauthorized",
    );
    let listener = login(&app, "listener", "listener-password").await;
    assert_error(
        &call(
            &app,
            Method::GET,
            "/web/api/stats/db",
            Some(&listener),
            None,
            &[],
        )
        .await,
        StatusCode::FORBIDDEN,
        "forbidden",
    );
    let admin = login(&app, "admin", "test-admin-password").await;
    let (status, _, body) = call(
        &app,
        Method::GET,
        "/web/api/stats/db",
        Some(&admin),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    for pool in [&body["main"], &body["cache"]] {
        for field in ["readOps", "writeOps", "slowQueries", "sizeBytes"] {
            assert!(pool[field].is_number(), "缺少数据库指标字段 {field}");
        }
        assert!(pool["sizeBytes"].as_u64().unwrap() > 0);
    }
    assert!(body["main"]["readOps"].as_u64().unwrap() > 0);
}

#[tokio::test]
async fn 重复会话_cookie不能绕过鉴权且未知接口返回_json_404() {
    let (_dir, _state, app) = fixture().await;
    let cookie = login(&app, "admin", "test-admin-password").await;
    assert_error(
        &call(
            &app,
            Method::GET,
            "/web/api/auth/me",
            Some(&format!("{cookie}; {cookie}")),
            None,
            &[],
        )
        .await,
        StatusCode::UNAUTHORIZED,
        "unauthorized",
    );
    let unknown = call(&app, Method::POST, "/web/api/unknown", None, None, &[]).await;
    assert_error(&unknown, StatusCode::NOT_FOUND, "not_found");
    assert_eq!(unknown.2["error"]["message"], "接口不存在");
    let static_page = call(&app, Method::GET, "/web/", None, None, &[]).await;
    assert_eq!(static_page.0, StatusCode::OK);
}
