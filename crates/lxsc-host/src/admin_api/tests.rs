//! 经完整客户端入口验证认证隔离、诊断聚合、领域复用与统一错误响应。

use axum::{
    Router,
    body::{Body, to_bytes},
};
use http::{HeaderMap, Method, Request, StatusCode, header};
use lxsc_proto::{PluginKind, Quality, SourceRole, host::User};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt as _;

use crate::{
    AppState,
    db::{PlaybackEvent, PlaybackLog, PluginRecord, UserPatch, now_ms},
    sources::tests::{create, manifest, service},
};

struct Fixture {
    _directory: tempfile::TempDir,
    state: AppState,
    app: Router,
    admin: User,
    key: String,
}
impl Fixture {
    async fn new() -> Self {
        let directory = tempfile::tempdir_in("/tmp").unwrap();
        let state = AppState::for_test(directory.path()).await;
        let admin = state.db.user(1).await.unwrap().unwrap();
        let (_, key) = state
            .auth
            .create_api_key(admin.id, "管理员自动化测试", 0)
            .await
            .unwrap();
        let app = crate::router::router(state.clone());
        Self {
            _directory: directory,
            state,
            app,
            admin,
            key,
        }
    }
    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, HeaderMap, Value) {
        let bearer = format!("Bearer {}", self.key);
        call(
            &self.app,
            method,
            path,
            &[("authorization", &bearer)],
            body.map(|value| value.to_string()),
        )
        .await
    }
}
async fn call(
    app: &Router,
    method: Method,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<String>,
) -> (StatusCode, HeaderMap, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "admin.test");
    if body.is_some() {
        request = request.header(header::CONTENT_TYPE, "application/json");
    }
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = app
        .clone()
        .oneshot(
            request
                .body(body.map_or_else(Body::empty, Body::from))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    let value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| panic!("响应应为 JSON：{}", String::from_utf8_lossy(&bytes)));
    (status, headers, value)
}
fn security(headers: &HeaderMap) {
    for (name, value) in [
        ("cache-control", "no-store"),
        ("pragma", "no-cache"),
        ("referrer-policy", "no-referrer"),
        ("x-content-type-options", "nosniff"),
    ] {
        assert_eq!(headers[name], value);
    }
}
fn error(response: &(StatusCode, HeaderMap, Value), status: StatusCode, code: &str) {
    assert_eq!(response.0, status, "{}", response.2);
    assert_eq!(response.2["error"]["code"], code);
    assert_eq!(response.1[header::CONTENT_TYPE], "application/json");
    security(&response.1);
    if status == StatusCode::UNAUTHORIZED {
        assert_eq!(response.1[header::WWW_AUTHENTICATE], "Bearer");
    }
}

#[tokio::test]
async fn 仅接受唯一非空标准bearer头而不接受cookie或查询密钥() {
    let f = Fixture::new().await;
    let cookie = format!("lxsc_session={}", f.state.auth.start_session(&f.admin));
    let valid = format!("Bearer {}", f.key);
    for (path, headers) in [
        ("/api/admin", vec![]),
        ("/api/admin/diagnostics", vec![]),
        ("/api/admin", vec![("cookie", cookie.as_str())]),
        ("/api/admin", vec![("authorization", "Basic test")]),
        ("/api/admin", vec![("authorization", "Bearer")]),
        ("/api/admin", vec![("authorization", "Bearer ")]),
        ("/api/admin", vec![("authorization", "Bearer  token")]),
        ("/api/admin", vec![("authorization", "Bearer token,token")]),
        (
            "/api/admin",
            vec![
                ("authorization", valid.as_str()),
                ("authorization", valid.as_str()),
            ],
        ),
    ] {
        error(
            &call(&f.app, Method::GET, path, &headers, None).await,
            StatusCode::UNAUTHORIZED,
            "unauthorized",
        );
    }
    for name in [
        "api_key",
        "apiKey",
        "key",
        "token",
        "access_token",
        "authorization",
        "%61piKey",
    ] {
        let path = format!("/api/admin?{name}={}", f.key);
        error(
            &call(&f.app, Method::GET, &path, &[], None).await,
            StatusCode::UNAUTHORIZED,
            "unauthorized",
        );
        error(
            &call(
                &f.app,
                Method::GET,
                &path,
                &[("authorization", &valid)],
                None,
            )
            .await,
            StatusCode::UNAUTHORIZED,
            "unauthorized",
        );
    }
    let response = call(
        &f.app,
        Method::GET,
        "/api/admin",
        &[("authorization", &format!("bEaReR {}", f.key))],
        None,
    )
    .await;
    assert_eq!(response.0, StatusCode::OK);
    security(&response.1);
}

#[tokio::test]
async fn 所有能力端点强制管理员权限且web仍然只接受cookie() {
    let f = Fixture::new().await;
    let listener = f
        .state
        .auth
        .create_user(
            "listener".into(),
            "listener-password".into(),
            false,
            Quality::K320,
        )
        .await
        .unwrap();
    let (_, key) = f
        .state
        .auth
        .create_api_key(listener.id, "普通用户", 0)
        .await
        .unwrap();
    let response = f.call(Method::GET, "/api/admin", None).await;
    let endpoints = response.2["endpoints"].as_array().unwrap();
    assert_eq!(endpoints.len(), 28);
    for endpoint in endpoints {
        let path = endpoint["path"].as_str().unwrap().replace("{id}", "1");
        let method: Method = endpoint["method"].as_str().unwrap().parse().unwrap();
        let response = call(
            &f.app,
            method.clone(),
            &path,
            &[("authorization", &format!("Bearer {key}"))],
            Some("{}".into()),
        )
        .await;
        error(&response, StatusCode::FORBIDDEN, "forbidden");
        assert_eq!(response.2["error"]["message"], "仅管理员可访问");
        error(
            &call(&f.app, method, &path, &[], None).await,
            StatusCode::UNAUTHORIZED,
            "unauthorized",
        );
    }
    let response = call(
        &f.app,
        Method::GET,
        "/web/api/plugins",
        &[("authorization", &format!("Bearer {}", f.key))],
        None,
    )
    .await;
    assert_eq!(response.0, StatusCode::UNAUTHORIZED);
    assert_eq!(response.2["error"]["code"], "unauthorized");
    // 角色在每一次 API key 使用时重新读取，不缓存管理员权限。
    let second = f
        .state
        .auth
        .create_user(
            "second-admin".into(),
            "second-admin-password".into(),
            true,
            Quality::K320,
        )
        .await
        .unwrap();
    let (_, second_key) = f
        .state
        .auth
        .create_api_key(second.id, "降级测试", 0)
        .await
        .unwrap();
    f.state
        .auth
        .update_user(
            second.id,
            UserPatch {
                is_admin: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    error(
        &call(
            &f.app,
            Method::GET,
            "/api/admin",
            &[("authorization", &format!("Bearer {second_key}"))],
            None,
        )
        .await,
        StatusCode::FORBIDDEN,
        "forbidden",
    );
}

#[tokio::test]
async fn 撤销过期密钥无效且认证限频保留retry_after() {
    let f = Fixture::new().await;
    let (revoked, key) = f
        .state
        .auth
        .create_api_key(f.admin.id, "撤销测试", 0)
        .await
        .unwrap();
    f.state
        .auth
        .delete_api_key(f.admin.id, revoked.id)
        .await
        .unwrap();
    error(
        &call(
            &f.app,
            Method::GET,
            "/api/admin",
            &[("authorization", &format!("Bearer {key}"))],
            None,
        )
        .await,
        StatusCode::UNAUTHORIZED,
        "wrong_credentials",
    );
    let (expired, key) = f
        .state
        .auth
        .create_api_key(f.admin.id, "过期测试", 1)
        .await
        .unwrap();
    f.state
        .db
        .main_write(move |conn| {
            conn.execute("UPDATE api_keys SET expires_at=1 WHERE id=?1", [expired.id])?;
            Ok(())
        })
        .await
        .unwrap();
    error(
        &call(
            &f.app,
            Method::GET,
            "/api/admin/diagnostics",
            &[("authorization", &format!("Bearer {key}"))],
            None,
        )
        .await,
        StatusCode::UNAUTHORIZED,
        "wrong_credentials",
    );
    for _ in 0..20 {
        error(
            &call(
                &f.app,
                Method::GET,
                "/api/admin",
                &[("authorization", "Bearer invalid-fixture-key")],
                None,
            )
            .await,
            StatusCode::UNAUTHORIZED,
            "wrong_credentials",
        );
    }
    let response = call(
        &f.app,
        Method::GET,
        "/api/admin",
        &[("authorization", "Bearer invalid-fixture-key")],
        None,
    )
    .await;
    error(&response, StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    assert!(
        response.1[header::RETRY_AFTER]
            .to_str()
            .unwrap()
            .parse::<u64>()
            .unwrap()
            > 0
    );
    assert!(response.2["error"]["retryAfterMs"].as_u64().unwrap() > 0);
    let (keys, _) = f.state.db.api_keys_page(f.admin.id, 50, 0).await.unwrap();
    assert!(
        keys.iter()
            .find(|key| key.label == "管理员自动化测试")
            .unwrap()
            .last_used_at
            .is_none()
    );
    assert_eq!(
        f.call(Method::GET, "/api/admin", None).await.0,
        StatusCode::OK
    );
    let (keys, _) = f.state.db.api_keys_page(f.admin.id, 50, 0).await.unwrap();
    assert!(
        keys.iter()
            .find(|key| key.label == "管理员自动化测试")
            .unwrap()
            .last_used_at
            .is_some()
    );
}

fn log(user: i64, track: &str, now: i64) -> PlaybackLog {
    PlaybackLog {
        id: 0,
        user_id: Some(user),
        plugin_id: None,
        client: Some("web".into()),
        playback_key: "fixture-playback".into(),
        track_id: track.into(),
        resolved_track_id: None,
        instance_id: None,
        instance_name: None,
        requested_quality: Some("320k".into()),
        quality: None,
        delivery: None,
        outcome: None,
        status: None,
        cached: false,
        started_at: now,
        updated_at: now,
    }
}
async fn add_log(
    state: &AppState,
    user: i64,
    track: &str,
    outcome: &str,
    instance: Option<&str>,
) -> i64 {
    let mut log = log(user, track, now_ms());
    log.id = state.db.begin_playback_log(log.clone()).await.unwrap();
    log.outcome = Some(outcome.into());
    log.instance_id = instance.map(str::to_owned);
    state
        .db
        .update_playback_log(
            log.clone(),
            vec![PlaybackEvent {
                at: now_ms(),
                stage: "music_url".into(),
                error: (outcome == "failed").then(|| "auth".into()),
                instance_id: instance.map(str::to_owned),
                ..Default::default()
            }],
        )
        .await
        .unwrap();
    log.id
}

#[tokio::test]
async fn 自发现综合诊断与管理读取完整且不泄露凭据() {
    let mut f = Fixture::new().await;
    let mut plugin_manifest = manifest("normal", SourceRole::Normal, false, false, false);
    plugin_manifest.settings = serde_json::from_value(json!([
        {"key":"secret", "label":"秘密", "type":"secret", "required":false, "default":"schema-private"}
    ])).unwrap();
    let (sources, _) = service(&f.state, vec![plugin_manifest.clone()]).await;
    let instance = sources
        .create(create("normal", None, Some("source-private")))
        .await
        .unwrap();
    sources
        .update(
            &instance.id,
            crate::sources::InstancePatch {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    f.state = f.state.with_sources_for_test(sources);
    let mut record = f.state.db.plugin("normal").await.unwrap().unwrap();
    record.settings = crate::secret::encrypt_fields(
        &plugin_manifest.settings,
        json!({"secret": "plugin-private"}).as_object().unwrap(),
        &f.state.secret_box,
    )
    .unwrap();
    f.state.db.upsert_plugin(&record).await.unwrap();
    let path = f._directory.path().join("plugins/sources/normal");
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(
        path.join("plugin.json"),
        serde_json::to_vec(&plugin_manifest).unwrap(),
    )
    .unwrap();
    f.state
        .db
        .upsert_plugin(&PluginRecord {
            id: "broken".into(),
            kind: PluginKind::Service,
            version: "1.0.0".into(),
            enabled: true,
            origin: "local".into(),
            origin_url: None,
            segment: Some("broken".into()),
            root_mount: false,
            settings: Default::default(),
            installed_at: now_ms(),
            updated_at: now_ms(),
        })
        .await
        .unwrap();
    f.state
        .db
        .set_plugin_fault("broken", Some("private-fault-text"))
        .await
        .unwrap();
    f.state.backups.update_settings(serde_json::from_value(json!({
        "passphrase":"backup-private-passphrase",
        "webdav":{"enabled":false,"url":"https://backup.invalid/","username":"backup-user","password":"backup-webdav-private"},
        "s3":{"enabled":false,"accessKeyId":"backup-access-id","secretAccessKey":"backup-s3-private"}
    })).unwrap()).await.unwrap();
    f.state
        .settings
        .update(
            json!({"customLyricsURL":"https://lyrics.invalid/?key=runtime-url-private"})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await
        .unwrap();
    let id = add_log(
        &f.state,
        f.admin.id,
        "tr-wy-test",
        "failed",
        Some(&instance.id),
    )
    .await;
    add_log(&f.state, f.admin.id, "tr-wy-success", "success", None).await;
    f.app = crate::router::router(f.state.clone());
    for path in [
        "/api/admin",
        "/api/admin/",
        "/api/admin/capabilities",
        "/api/admin/diagnostics",
        "/api/admin/plugins",
        "/api/admin/plugins/normal",
        "/api/admin/sources",
        "/api/admin/settings",
        "/api/admin/playback/logs",
        "/api/admin/users",
        "/api/admin/stats/db",
        "/api/admin/stats/now-playing",
        "/api/admin/backups",
    ] {
        let response = f.call(Method::GET, path, None).await;
        assert_eq!(response.0, StatusCode::OK, "{path}: {}", response.2);
        security(&response.1);
        let text = response.2.to_string();
        for secret in [
            &f.key,
            "test-admin-password",
            "source-private",
            "plugin-private",
            "schema-private",
            "private-fault-text",
            "backup-private-passphrase",
            "backup-webdav-private",
            "backup-access-id",
            "backup-s3-private",
            "runtime-url-private",
            &hex::encode(Sha256::digest(f.key.as_bytes())),
        ] {
            assert!(!text.contains(secret), "{path} 泄露 {secret}");
        }
        assert!(
            !text.contains("passwordEnc")
                && !text.contains("keyHash")
                && !text.contains("credentialVersion")
        );
    }
    let response = f.call(Method::GET, "/api/admin", None).await;
    assert_eq!(response.2["basePath"], "/api/admin");
    assert_eq!(response.2["apiVersion"], "1");
    assert_eq!(
        response.2["admin"],
        json!({"id":f.admin.id,"name":f.admin.name,"isAdmin":true})
    );
    let response = f.call(Method::GET, "/api/admin/diagnostics", None).await;
    assert!(
        response.2["host"]["db"]["main"]["readOps"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert!(response.2["host"]["db"]["cache"].is_object());
    assert!(response.2["host"]["nowMs"].as_i64().unwrap() > 0);
    assert!(
        response.2["issues"]["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|plugin| plugin["id"] == "broken" && plugin["manifestMissing"] == true)
    );
    assert_eq!(response.2["issues"]["instances"][0]["id"], instance.id);
    assert_eq!(
        response.2["recentPlaybackLogs"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        response.2["recentPlaybackLogs"][0]["events"][0]["error"],
        "auth"
    );
    let response = f
        .call(
            Method::GET,
            "/api/admin/diagnostics?onlyFailed=false&logLimit=1",
            None,
        )
        .await;
    assert_eq!(
        response.2["recentPlaybackLogs"].as_array().unwrap().len(),
        1
    );
    assert_eq!(response.2["recentPlaybackLogs"][0]["outcome"], "success");
    let response = f.call(Method::GET, "/api/admin/plugins/normal", None).await;
    assert_eq!(
        response.2["plugin"]["settings"]["secret"],
        json!({"isSet":true})
    );
    assert!(response.2["plugin"]["settingsSchema"][0]["default"].is_null());
    let response = f
        .call(Method::GET, &format!("/api/admin/playback/logs/{id}"), None)
        .await;
    assert_eq!(response.2["log"]["id"], id);
    assert_eq!(response.2["events"][0]["error"], "auth");
    let response = f
        .call(
            Method::PATCH,
            "/api/admin/settings",
            Some(json!({"streamMode":"proxy","sourceConcurrency":4})),
        )
        .await;
    assert_eq!(response.0, StatusCode::OK);
    assert_eq!(response.2["settings"]["streamMode"], "proxy");
    assert_eq!(f.state.settings.snapshot().source_concurrency, 4);
    let response = f.call(Method::GET, "/api/admin/settings", None).await;
    assert_eq!(response.2["settings"]["sourceConcurrency"], 4);
    let raw = f.state.db.setting("sourceConcurrency").await.unwrap();
    assert_eq!(raw.as_deref(), Some("4"));
    let response = f
        .call(
            Method::GET,
            &format!("/api/admin/sources/instances/{}", instance.id),
            None,
        )
        .await;
    assert_eq!(response.0, StatusCode::OK);
    assert_eq!(response.2["fields"]["apiKey"], json!({"isSet":true}));
    assert!(response.2["schedule"].is_array());
    let response = f
        .call(
            Method::GET,
            &format!(
                "/api/admin/sources/instances/{}/statistics?hours=24",
                instance.id
            ),
            None,
        )
        .await;
    assert_eq!(response.0, StatusCode::OK);
    assert_eq!(response.2["trend"].as_array().unwrap().len(), 24);
    let response = f
        .call(
            Method::PATCH,
            &format!("/api/admin/sources/instances/{}", instance.id),
            Some(json!({"name":"运维修改","role":"fallback","fields":{"label":"新标签"}})),
        )
        .await;
    assert_eq!(response.0, StatusCode::OK);
    assert_eq!(response.2["name"], "运维修改");
    assert_eq!(response.2["role"], "fallback");
    for body in [None, Some(json!({}))] {
        assert_eq!(
            f.call(
                Method::POST,
                &format!(
                    "/api/admin/sources/instances/{}/reset-schedule",
                    instance.id
                ),
                body.clone()
            )
            .await
            .0,
            StatusCode::OK
        );
        error(
            &f.call(
                Method::POST,
                &format!("/api/admin/sources/instances/{}/check-update", instance.id),
                body,
            )
            .await,
            StatusCode::BAD_REQUEST,
            "bad_request",
        );
    }
    assert_eq!(
        f.call(
            Method::DELETE,
            &format!("/api/admin/sources/instances/{}", instance.id),
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    error(
        &f.call(
            Method::GET,
            &format!("/api/admin/sources/instances/{}", instance.id),
            None,
        )
        .await,
        StatusCode::NOT_FOUND,
        "not_found",
    );
}

#[tokio::test]
async fn 全站日志分页和筛选含事件涉及实例并清理不可信错误文本() {
    let f = Fixture::new().await;
    let id = add_log(&f.state, f.admin.id, "tr-wy-first", "failed", None).await;
    add_log(&f.state, f.admin.id, "tr-wy-second", "success", None).await;
    let at = now_ms();
    let events = [
        ("source_paused", "paused"),
        ("media_probe", "expired"),
        ("url_cache_invalidated", "expired"),
        ("prepare", "no_source"),
        ("source_paused", "paused private-fixture-key"),
        (
            "music_url",
            "https://audio.invalid/?key=private-fixture-key",
        ),
    ]
    .into_iter()
    .map(|(stage, error)| PlaybackEvent {
        at,
        stage: stage.into(),
        instance_id: Some("src-attempt".into()),
        error: Some(error.into()),
        ..Default::default()
    })
    .collect();
    f.state
        .db
        .append_playback_events(id, events, at)
        .await
        .unwrap();
    for query in [
        "outcome=failed",
        "trackId=tr-wy-first",
        "instanceId=src-attempt",
    ] {
        let response = f
            .call(
                Method::GET,
                &format!("/api/admin/playback/logs?{query}"),
                None,
            )
            .await;
        assert_eq!(response.0, StatusCode::OK);
        assert_eq!(response.2["total"], 1);
        assert_eq!(response.2["items"][0]["id"], id);
    }
    let response = f
        .call(Method::GET, "/api/admin/playback/logs?page=1&limit=1", None)
        .await;
    assert_eq!(response.2["total"], 2);
    assert_eq!(response.2["hasMore"], true);
    let response = f
        .call(Method::GET, "/api/admin/playback/logs?page=2&limit=1", None)
        .await;
    assert_eq!(response.2["items"][0]["id"], id);
    assert_eq!(response.2["hasMore"], false);
    let response = f
        .call(Method::GET, &format!("/api/admin/playback/logs/{id}"), None)
        .await;
    let events = &response.2["events"];
    assert_eq!(events.as_array().unwrap().len(), 7);
    assert_eq!(events[1]["error"], "paused");
    assert_eq!(events[2]["error"], "expired");
    assert_eq!(events[3]["error"], "expired");
    assert_eq!(events[4]["error"], "no_source");
    assert_eq!(events[5]["error"], "upstream_error");
    assert_eq!(events[6]["error"], "upstream_error");
    assert!(!response.2.to_string().contains("private-fixture-key"));
    let snapshot = f.call(Method::GET, "/api/admin/diagnostics", None).await;
    assert_eq!(&snapshot.2["recentPlaybackLogs"][0]["events"], events);
    assert!(!snapshot.2.to_string().contains("private-fixture-key"));
}

async fn operator(f: &Fixture) {
    use std::os::unix::fs::PermissionsExt;
    let path = f._directory.path().join("plugins/services/operator");
    std::fs::create_dir_all(path.join("bin")).unwrap();
    let manifest = json!({
        "id":"operator", "name":"运维测试", "version":"1.0.0", "kind":"service", "protocol":1,
        "description":"离线进程测试", "entry":{"linux-amd64":"bin/plugin","linux-arm64":"bin/plugin"},
        "settings":[{"key":"credential","label":"秘密","type":"secret","required":false,"default":null}],
        "service":{"segment":"operator","rootPaths":["/api/admin/diagnostics"],"label":"测试"}
    });
    std::fs::write(path.join("plugin.json"), manifest.to_string()).unwrap();
    std::fs::write(path.join("bin/plugin"), "#!/bin/sh\nexec /bin/sleep 30\n").unwrap();
    std::fs::set_permissions(
        path.join("bin/plugin"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    f.state
        .db
        .upsert_plugin(&PluginRecord {
            id: "operator".into(),
            kind: PluginKind::Service,
            version: "1.0.0".into(),
            enabled: false,
            origin: "local".into(),
            origin_url: None,
            segment: Some("operator".into()),
            root_mount: false,
            settings: Default::default(),
            installed_at: now_ms(),
            updated_at: now_ms(),
        })
        .await
        .unwrap();
    f.state
        .supervisor
        .discover_and_start(&f._directory.path().join("plugins"))
        .await
        .unwrap();
}

/// 不依赖格式化器的级别过滤，直接捕获审计字段；须经 capture_dispatch 登记以免并行测试丢事件。
struct AuditCapture {
    logs: crate::sources::tests::DownloadLogs,
    next_span: std::sync::atomic::AtomicU64,
}
impl tracing::Subscriber for AuditCapture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn register_callsite(
        &self,
        _: &'static tracing::Metadata<'static>,
    ) -> tracing::subscriber::Interest {
        tracing::subscriber::Interest::always()
    }
    fn max_level_hint(&self) -> Option<tracing::metadata::LevelFilter> {
        Some(tracing::metadata::LevelFilter::TRACE)
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(
            self.next_span
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                + 1,
        )
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        use std::io::Write as _;
        struct Fields(String);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.push_str(&format!("{}={value:?}\n", field.name()));
            }
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                self.0.push_str(&format!("{}={value}\n", field.name()));
            }
        }
        let mut fields = Fields(String::new());
        event.record(&mut fields);
        self.logs.clone().write_all(fields.0.as_bytes()).unwrap();
    }
}

#[tokio::test]
async fn 插件操作复用领域脱敏并审计且web挂载拒绝管理员保留路径() {
    use tracing::instrument::WithSubscriber as _;
    let f = Fixture::new().await;
    operator(&f).await;
    let logs = crate::sources::tests::DownloadLogs::default();
    let dispatch = crate::sources::tests::capture_dispatch(AuditCapture {
        logs: logs.clone(),
        next_span: Default::default(),
    });
    let response = f
        .call(
            Method::PATCH,
            "/api/admin/plugins/operator/settings",
            Some(json!({"settings":{"credential":"audit-private-value"}})),
        )
        .with_subscriber(dispatch)
        .await;
    assert_eq!(response.0, StatusCode::OK, "{}", response.2);
    assert_eq!(
        response.2["plugin"]["settings"]["credential"],
        json!({"isSet":true})
    );
    assert!(!response.2.to_string().contains("audit-private-value"));
    let text = logs.text();
    assert!(
        text.contains("user_id=1") && text.contains("user_name=admin"),
        "审计字段未捕获：{text}"
    );
    assert!(text.contains("PATCH") && text.contains("/api/admin/plugins/operator/settings"));
    assert!(
        !text.contains("audit-private-value")
            && !text.contains(&f.key)
            && !text.contains("test-admin-password")
    );
    let cookie = format!("lxsc_session={}", f.state.auth.start_session(&f.admin));
    for body in [
        json!({"segment":"operator","rootMount":true}),
        json!({"segment":"api","rootMount":false}),
    ] {
        let response = call(
            &f.app,
            Method::PUT,
            "/web/api/plugins/operator/mount",
            &[("cookie", &cookie)],
            Some(body.to_string()),
        )
        .await;
        error(&response, StatusCode::CONFLICT, "conflict");
    }
    for (operation, body, enabled) in [
        ("enable", None, true),
        ("restart", Some(json!({})), true),
        ("disable", Some(json!({})), false),
        ("enable", Some(json!({})), true),
        ("restart", None, true),
        ("disable", None, false),
    ] {
        let response = f
            .call(
                Method::POST,
                &format!("/api/admin/plugins/operator/{operation}"),
                body,
            )
            .await;
        assert_eq!(response.0, StatusCode::OK, "{operation}: {}", response.2);
        assert_eq!(response.2["plugin"]["enabled"], enabled);
        security(&response.1);
    }
    error(
        &f.call(Method::POST, "/api/admin/plugins/operator/restart", None)
            .await,
        StatusCode::BAD_REQUEST,
        "bad_request",
    );
    f.state.supervisor.shutdown().await;
}

#[tokio::test]
async fn 插件索引支持自定义url和升级状态并且不回显签名查询() {
    let f = Fixture::new().await;
    operator(&f).await;
    f.state
        .settings
        .update(
            json!({"networkAllowPrivate":true})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await
        .unwrap();
    let index = json!({"index":1,"plugins":[{"id":"operator","name":"运维测试","kind":"service","description":"测试","versions":[
        {"version":"2.0.0","protocol":1,"url":"https://packages.invalid/operator.tar.gz?signature=private-index-signature","sha256":"a".repeat(64),"size":1}
    ]}]});
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new().route(
        "/index.json",
        axum::routing::get(move || {
            let index = index.clone();
            async move { axum::Json(index) }
        }),
    );
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let url = format!("http://{address}/index.json?signature=private-request-signature");
    let path = format!(
        "/api/admin/plugins/index?url={}&mirror=true",
        percent_encoding::utf8_percent_encode(&url, percent_encoding::NON_ALPHANUMERIC)
    );
    let response = f.call(Method::GET, &path, None).await;
    assert_eq!(response.0, StatusCode::OK, "{}", response.2);
    assert_eq!(response.2["plugins"][0]["installed"], true);
    assert_eq!(response.2["plugins"][0]["updateAvailable"], true);
    assert!(!response.2.to_string().contains("private-index-signature"));
    assert!(!response.2.to_string().contains("private-request-signature"));
    task.abort();
    let _ = task.await;
}

#[tokio::test]
async fn 音源实测与持久化调度诊断重置工作流() {
    let mut f = Fixture::new().await;
    let (sources, mock) = service(
        &f.state,
        vec![manifest("normal", SourceRole::Normal, false, false, false)],
    )
    .await;
    mock.capabilities("normal", &["wy"], &[Quality::K320]);
    let instance = sources
        .create(create("normal", None, Some("source-test-private")))
        .await
        .unwrap();
    let mut track = crate::sources::tests::track("wy", "example");
    track.id = Some(track.host_id());
    let track_id = track.host_id();
    f.state
        .db
        .cache_catalog_tracks(vec![track], now_ms())
        .await
        .unwrap();
    mock.plan(
        "normal",
        "example",
        Quality::K320,
        crate::sources::tests::Plan::error(lxsc_proto::ErrorCode::Auth),
    );
    f.state = f.state.with_sources_for_test(sources);
    f.app = crate::router::router(f.state.clone());
    let response = f
        .call(
            Method::POST,
            &format!("/api/admin/sources/instances/{}/test", instance.id),
            Some(json!({"trackId":track_id,"quality":"320k"})),
        )
        .await;
    assert!(!matches!(
        response.0,
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
    ));
    assert_eq!(mock.calls().len(), 1);
    assert!(!response.2.to_string().contains("source-test-private"));
    // 重启后按内容指纹恢复真实调度事实，不使用等待长冷却的时间型测试。
    let now = now_ms();
    let payload = json!({"version":1,"fingerprint":instance.fingerprint,"keys":[{
        "platform":"wy","action":"musicUrl","samples":[{"at":now,"weight":-1.0,"ms":-1}],
        "consecutive":2,"lastFail":now,"cooldown":now+30000,"retryUntil":now+60000
    }]})
    .to_string();
    f.state
        .db
        .save_source_schedule(instance.id.clone(), instance.fingerprint.clone(), payload)
        .await
        .unwrap();
    let (restored, _) = service(
        &f.state,
        vec![manifest("normal", SourceRole::Normal, false, false, false)],
    )
    .await;
    f.state = f.state.with_sources_for_test(restored);
    f.app = crate::router::router(f.state.clone());
    let response = f.call(Method::GET, "/api/admin/diagnostics", None).await;
    assert_eq!(response.0, StatusCode::OK);
    assert_eq!(response.2["summary"]["sources"]["coolingSchedules"], 1);
    assert_eq!(
        response.2["issues"]["schedules"][0]["consecutiveFailures"],
        2
    );
    assert_eq!(
        response.2["issues"]["schedules"][0]["instanceId"],
        instance.id
    );
    assert_eq!(
        f.call(
            Method::POST,
            &format!(
                "/api/admin/sources/instances/{}/reset-schedule",
                instance.id
            ),
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    let response = f.call(Method::GET, "/api/admin/diagnostics", None).await;
    assert!(
        response.2["issues"]["schedules"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(response.2["summary"]["sources"]["coolingSchedules"], 0);
}

#[tokio::test]
async fn 未知路由方法查询正文错误全部json且含安全头() {
    let f = Fixture::new().await;
    for path in ["/api/admin/nonexistent", "/api/admin/nonexistent/nested"] {
        error(
            &f.call(Method::GET, path, None).await,
            StatusCode::NOT_FOUND,
            "not_found",
        );
        error(
            &f.call(Method::POST, path, Some(json!({}))).await,
            StatusCode::NOT_FOUND,
            "not_found",
        );
    }
    for (method, path) in [
        (Method::POST, "/api/admin"),
        (Method::PUT, "/api/admin/diagnostics"),
        (Method::DELETE, "/api/admin/settings"),
    ] {
        error(
            &f.call(method, path, None).await,
            StatusCode::METHOD_NOT_ALLOWED,
            "bad_request",
        );
    }
    for path in [
        "/api/admin/diagnostics?logLimit=0",
        "/api/admin/diagnostics?logLimit=101",
        "/api/admin/diagnostics?onlyFailed=maybe",
        "/api/admin/users?page=0",
        "/api/admin/stats/now-playing?limit=201",
        "/api/admin/playback/logs?outcome=invalid",
        "/api/admin/catalog/search?q=",
        "/api/admin/catalog/search?q=test&limit=101",
        "/api/admin/playback/logs/not-an-id",
    ] {
        error(
            &f.call(Method::GET, path, None).await,
            StatusCode::BAD_REQUEST,
            "bad_request",
        );
    }
    let bearer = format!("Bearer {}", f.key);
    for body in ["not-json", "[]", "{\"streamMode\":123}"] {
        error(
            &call(
                &f.app,
                Method::PATCH,
                "/api/admin/settings",
                &[("authorization", &bearer)],
                Some(body.into()),
            )
            .await,
            StatusCode::BAD_REQUEST,
            "bad_request",
        );
    }
    error(
        &call(
            &f.app,
            Method::PATCH,
            "/api/admin/settings",
            &[("authorization", &bearer)],
            Some(" ".repeat(2 * 1024 * 1024 + 1)),
        )
        .await,
        StatusCode::PAYLOAD_TOO_LARGE,
        "limit_exceeded",
    );
    for body in ["not-json", "{\"unexpected\":true}", "null"] {
        error(
            &call(
                &f.app,
                Method::POST,
                "/api/admin/plugins/missing/restart",
                &[("authorization", &bearer)],
                Some(body.into()),
            )
            .await,
            StatusCode::BAD_REQUEST,
            "bad_request",
        );
    }
    for body in [None, Some("{}".into())] {
        error(
            &call(
                &f.app,
                Method::POST,
                "/api/admin/plugins/missing/restart",
                &[("authorization", &bearer)],
                body,
            )
            .await,
            StatusCode::NOT_FOUND,
            "not_found",
        );
    }
}

#[tokio::test]
async fn 管理员api创建音源实例复用校验脱敏并审计() {
    use tracing::instrument::WithSubscriber as _;
    let mut f = Fixture::new().await;
    let (sources, _) = service(
        &f.state,
        vec![manifest("normal", SourceRole::Normal, false, false, false)],
    )
    .await;
    f.state = f.state.with_sources_for_test(sources);
    f.app = crate::router::router(f.state.clone());

    let logs = crate::sources::tests::DownloadLogs::default();
    let dispatch = crate::sources::tests::capture_dispatch(AuditCapture {
        logs: logs.clone(),
        next_span: Default::default(),
    });
    let response = f
        .call(
            Method::POST,
            "/api/admin/sources/instances",
            Some(json!({
                "pluginId": "normal",
                "name": "运维新建音源",
                "enabled": true,
                "role": "fallback",
                "fields": {
                    "apiKey": "create-secret-private",
                    "label": "https://meting.invalid/api?token=create-query-private"
                }
            })),
        )
        .with_subscriber(dispatch)
        .await;
    assert_eq!(response.0, StatusCode::OK, "{}", response.2);
    security(&response.1);
    let id = response.2["id"].as_str().unwrap().to_owned();
    assert_eq!(response.2["pluginId"], "normal");
    assert_eq!(response.2["name"], "运维新建音源");
    assert_eq!(response.2["role"], "fallback");
    assert_eq!(response.2["fields"]["apiKey"], json!({"isSet": true}));
    assert_eq!(response.2["fields"]["label"], "https://meting.invalid/api");
    let body_text = response.2.to_string();
    assert!(!body_text.contains("create-secret-private"));
    assert!(!body_text.contains("create-query-private"));

    let audit = logs.text();
    assert!(
        audit.contains("POST") && audit.contains("/api/admin/sources/instances"),
        "审计日志未记录创建操作：{audit}"
    );
    assert!(!audit.contains("create-secret-private") && !audit.contains("create-query-private"));

    let detail = f
        .call(
            Method::GET,
            &format!("/api/admin/sources/instances/{id}"),
            None,
        )
        .await;
    assert_eq!(detail.0, StatusCode::OK);
    assert_eq!(detail.2["name"], "运维新建音源");
    assert_eq!(detail.2["role"], "fallback");

    error(
        &f.call(
            Method::POST,
            "/api/admin/sources/instances",
            Some(json!({"name": "缺少pluginId"})),
        )
        .await,
        StatusCode::BAD_REQUEST,
        "bad_request",
    );
    error(
        &f.call(
            Method::POST,
            "/api/admin/sources/instances",
            Some(json!({"pluginId": "missing", "name": "未知插件"})),
        )
        .await,
        StatusCode::NOT_FOUND,
        "not_found",
    );
    error(
        &f.call(
            Method::POST,
            "/api/admin/sources/instances",
            Some(json!({"pluginId": "normal", "name": "未知角色", "role": "primary"})),
        )
        .await,
        StatusCode::BAD_REQUEST,
        "bad_request",
    );
}
