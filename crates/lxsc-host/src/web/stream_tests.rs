use super::*;
use axum::body::{Body, to_bytes};
use http::{Request, StatusCode, header};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(app: &Router, path: &str, cookie: Option<&str>) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .uri(path)
        .header(header::HOST, "web.test");
    if let Some(cookie) = cookie {
        request = request.header(header::COOKIE, cookie);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}
async fn login(app: &Router, name: &str, password: &str) -> String {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/web/api/auth/login")
                .header(header::HOST, "web.test")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"username":name,"password":password}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}
fn log(user: i64) -> PlaybackLog {
    serde_json::from_value(json!({"id":0,"userId":user,"playbackKey":crate::secret::random_token(16),"trackId":"tr-wy-a","cached":false,"startedAt":now_ms(),"updatedAt":now_ms()})).unwrap()
}

#[tokio::test]
async fn 预取接口鉴权参数校验且不泄露上游地址或失败详情() {
    use crate::{
        media::probe::tests::{HttpAudio, audio, private_network},
        sources::tests::{Plan, create, manifest, service},
    };
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::for_test(dir.path()).await;
    let (sources, mock) = service(
        &state,
        vec![manifest(
            "normal",
            lxsc_proto::SourceRole::Normal,
            false,
            false,
            false,
        )],
    )
    .await;
    sources.create(create("normal", None, None)).await.unwrap();
    let state = state.with_sources_for_test(sources);
    private_network(&state.settings).await;
    let mut track = crate::sources::tests::track("wy", "a");
    track.id = Some(track.host_id());
    let mut failure_track = crate::sources::tests::track("wy", "b");
    failure_track.id = Some(failure_track.host_id());
    state
        .db
        .cache_catalog_tracks(vec![track, failure_track], now_ms())
        .await
        .unwrap();
    let app = crate::router::router(state.clone());
    let send = |cookie: Option<&str>, track_id: &str| {
        let mut builder = Request::builder()
            .method(Method::POST)
            .uri("/web/api/playback/prefetch")
            .header(header::HOST, "web.test")
            .header(header::ORIGIN, "http://web.test")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(cookie) = cookie {
            builder = builder.header(header::COOKIE, cookie);
        }
        let body = json!({"trackId": track_id, "quality": "320k"});
        app.clone()
            .oneshot(builder.body(Body::from(body.to_string())).unwrap())
    };
    let response = send(None, "tr-wy-a").await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    for track_id in ["", "   "] {
        let cookie = login(&app, "admin", "test-admin-password").await;
        let response = send(Some(&cookie), track_id).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    let cookie = login(&app, "admin", "test-admin-password").await;
    let server = HttpAudio::start(audio("mp3").await, StatusCode::OK, HeaderMap::new()).await;
    mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::url(&server.url, std::time::Duration::ZERO),
    );
    let response = send(Some(&cookie), "tr-wy-a").await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body_text = String::from_utf8_lossy(&body);
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["warmed"], true);
    assert!(!body_text.contains("http://127.0.0.1"));
    assert!(!body_text.contains(&server.url));

    mock.plan(
        "normal",
        "b",
        Quality::K320,
        Plan::error(lxsc_proto::ErrorCode::Unavailable),
    );
    let response = send(Some(&cookie), "tr-wy-b").await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body_text = String::from_utf8_lossy(&body);
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value, json!({"warmed": false, "cached": false}));
    assert!(!body_text.contains("http://127.0.0.1"));
    assert!(!body_text.contains(&server.url));
    state.playback.shutdown().await;
    state.sources.shutdown().await;
    server.close().await;
}

#[tokio::test]
async fn 最近诊断仅本人可读_管理员可读全部且事件权限共用同一事务() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::for_test(dir.path()).await;
    let user = state
        .db
        .create_user(
            "listener".into(),
            state.secret_box.encrypt("listener-password").unwrap(),
            false,
            Quality::K320,
        )
        .await
        .unwrap();
    let other = state
        .db
        .create_user(
            "other".into(),
            state.secret_box.encrypt("other-password").unwrap(),
            false,
            Quality::K320,
        )
        .await
        .unwrap();
    let own = state.db.begin_playback_log(log(user.id)).await.unwrap();
    let foreign = state.db.begin_playback_log(log(other.id)).await.unwrap();
    state
        .db
        .append_playback_events(
            own,
            vec![PlaybackEvent {
                at: now_ms(),
                stage: "media_probe".into(),
                ..Default::default()
            }],
            now_ms(),
        )
        .await
        .unwrap();
    let app = crate::router::router(state.clone());
    assert_eq!(
        call(&app, "/web/api/playback/logs", None).await.0,
        StatusCode::UNAUTHORIZED
    );
    let cookie = login(&app, "listener", "listener-password").await;
    let (status, body) = call(&app, "/web/api/playback/logs?userId=1", Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 1);
    assert_eq!(body["items"][0]["id"], own);
    let (status, body) = call(
        &app,
        &format!("/web/api/playback/logs/{own}"),
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["events"][0]["stage"], "media_probe");
    assert_eq!(
        call(
            &app,
            &format!("/web/api/playback/logs/{foreign}/events"),
            Some(&cookie)
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(&app, "/web/api/playback/logs?page=0", Some(&cookie))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let admin = login(&app, "admin", "test-admin-password").await;
    let (_, body) = call(&app, "/web/api/playback/logs", Some(&admin)).await;
    assert_eq!(body["total"], 2);
    assert_eq!(
        call(
            &app,
            &format!("/web/api/playback/logs/{foreign}"),
            Some(&admin)
        )
        .await
        .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn 取流不信任用户_id_并保留播放_502_reason_与参数错误() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::for_test(dir.path()).await;
    let mut track = crate::sources::tests::track("wy", "a");
    track.id = Some(track.host_id());
    state
        .db
        .cache_catalog_tracks(vec![track], now_ms())
        .await
        .unwrap();
    let app = crate::router::router(state.clone());
    let cookie = login(&app, "admin", "test-admin-password").await;
    assert_eq!(
        call(&app, "/web/api/stream/tr-wy-a", None).await.0,
        StatusCode::UNAUTHORIZED
    );
    let (status, body) = call(&app, "/web/api/stream/tr-wy-a?record=false", Some(&cookie)).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["error"]["code"], "unavailable");
    assert_eq!(body["error"]["reason"], "no_source");
    for query in ["userId=2", "secure=2", "quality=bad-quality"] {
        assert_eq!(
            call(
                &app,
                &format!("/web/api/stream/tr-wy-a?{query}"),
                Some(&cookie)
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    state.playback.shutdown().await;
}

#[tokio::test]
async fn 网页_secure_参数让_http_音频走相同代理并保留下载文件名() {
    use crate::{
        media::probe::tests::{HttpAudio, audio, private_network},
        sources::tests::{Plan, create, manifest, service},
    };
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::for_test(dir.path()).await;
    let (sources, mock) = service(
        &state,
        vec![manifest(
            "normal",
            lxsc_proto::SourceRole::Normal,
            false,
            false,
            false,
        )],
    )
    .await;
    sources.create(create("normal", None, None)).await.unwrap();
    let state = state.with_sources_for_test(sources);
    private_network(&state.settings).await;
    let mut track = crate::sources::tests::track("wy", "a");
    track.id = Some(track.host_id());
    state
        .db
        .cache_catalog_tracks(vec![track], now_ms())
        .await
        .unwrap();
    let bytes = audio("mp3").await;
    let server = HttpAudio::start(bytes.clone(), StatusCode::OK, HeaderMap::new()).await;
    mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::url(&server.url, std::time::Duration::ZERO),
    );
    let app = crate::router::router(state.clone());
    let cookie = login(&app, "admin", "test-admin-password").await;
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/web/api/stream/tr-wy-a?secure=1&purpose=download")
                .header(header::HOST, "web.test")
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response.headers()[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .contains("filename*=UTF-8''")
    );
    assert_eq!(
        to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .as_ref(),
        bytes
    );
    state.playback.shutdown().await;
    state.sources.shutdown().await;
    server.close().await;
}
