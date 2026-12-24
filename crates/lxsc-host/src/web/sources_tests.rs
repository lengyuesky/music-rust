use super::*;
use crate::sources::tests::{manifest, service};
use axum::body::{Body, to_bytes};
use http::{Method, Request, StatusCode, header};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(
    app: &Router,
    method: Method,
    path: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, http::HeaderMap, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "web.test");
    if let Some(cookie) = cookie {
        request = request.header(header::COOKIE, cookie);
    }
    if body.is_some() {
        request = request.header(header::CONTENT_TYPE, "application/json");
    }
    let response = app
        .clone()
        .oneshot(
            request
                .body(body.map_or_else(Body::empty, |value| Body::from(value.to_string())))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, headers, serde_json::from_slice(&bytes).unwrap())
}
async fn login(app: &Router, name: &str, password: &str) -> String {
    let (status, headers, _) = call(
        app,
        Method::POST,
        "/web/api/auth/login",
        None,
        Some(json!({"username":name,"password":password})),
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

#[tokio::test]
async fn 音源_web_要求管理员并遵循_csrf_与脱敏补丁() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::for_test(dir.path()).await;
    let (sources, _) = service(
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
    let state = state.with_sources_for_test(sources);
    let app = crate::router::router(state.clone());
    assert_eq!(
        call(&app, Method::GET, "/web/api/sources", None, None)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    state
        .db
        .create_user(
            "listener".into(),
            state.secret_box.encrypt("listener-password").unwrap(),
            false,
            Quality::K320,
        )
        .await
        .unwrap();
    let listener = login(&app, "listener", "listener-password").await;
    assert_eq!(
        call(&app, Method::GET, "/web/api/sources", Some(&listener), None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let cookie = login(&app, "admin", "test-admin-password").await;
    let (status, _, body) = call(
        &app,
        Method::POST,
        "/web/api/sources/instances",
        Some(&cookie),
        Some(json!({"pluginId":"normal","name":"实例","fields":{"apiKey":"不回显的测试密钥"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["fields"]["apiKey"], json!({"isSet":true}));
    assert!(!body.to_string().contains("不回显的测试密钥"));
    let id = body["id"].as_str().unwrap();
    let path = format!("/web/api/sources/instances/{id}");
    let (status, _, edited) = call(
        &app,
        Method::PATCH,
        &path,
        Some(&cookie),
        Some(json!({"fields":{"label":"新标签"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(edited["fields"]["apiKey"], json!({"isSet":true}));
    assert_eq!(edited["fields"]["label"], "新标签");
    let (_, _, list) = call(&app, Method::GET, "/web/api/sources", Some(&cookie), None).await;
    assert_eq!(list["items"][0]["instances"].as_array().unwrap().len(), 1);
    assert!(!list.to_string().contains("不回显的测试密钥"));
    assert!(list["items"][0]["source"]["instance"]["fields"][0]["default"].is_null());
    let stats = format!("{path}/statistics?hours=24");
    let (status, _, body) = call(&app, Method::GET, &stats, Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"]["calls"], 0);
    assert_eq!(body["trend"].as_array().unwrap().len(), 24);
    assert_eq!(
        call(
            &app,
            Method::GET,
            &format!("{path}/statistics?hours=2"),
            Some(&cookie),
            None
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(
            &app,
            Method::POST,
            &format!("{path}/reset-schedule"),
            Some(&cookie),
            Some(json!({}))
        )
        .await
        .0,
        StatusCode::OK
    );
    let (status, _, body) = call(
        &app,
        Method::POST,
        &format!("{path}/check-update"),
        Some(&cookie),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "bad_request");
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PATCH)
                .uri(&path)
                .header(header::HOST, "web.test")
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, "https://elsewhere.test")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        call(&app, Method::DELETE, &path, Some(&cookie), Some(json!({})))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        call(&app, Method::GET, &path, Some(&cookie), None).await.0,
        StatusCode::NOT_FOUND
    );
    state.playback.shutdown().await;
    state.sources.shutdown().await;
}

#[tokio::test]
async fn 音源_web_默认主力并可修改角色且预览调度顺序() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::for_test(dir.path()).await;
    let (sources, _) = service(
        &state,
        vec![manifest(
            "backup",
            lxsc_proto::SourceRole::Fallback,
            false,
            false,
            false,
        )],
    )
    .await;
    let state = state.with_sources_for_test(sources);
    let app = crate::router::router(state.clone());
    let cookie = login(&app, "admin", "test-admin-password").await;
    let mut created = Vec::new();
    for name in ["甲", "乙"] {
        let (status, _, value) = call(
            &app,
            Method::POST,
            "/web/api/sources/instances",
            Some(&cookie),
            Some(json!({"pluginId":"backup","name":name})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        // 清单声明 fallback 也不会替管理员决定。
        assert_eq!(value["role"], "normal");
        assert!(value.get("tier").is_none());
        created.push(value);
    }
    let path = format!(
        "/web/api/sources/instances/{}",
        created[1]["id"].as_str().unwrap()
    );
    let (status, _, edited) = call(
        &app,
        Method::PATCH,
        &path,
        Some(&cookie),
        Some(json!({"role":"fallback","tier":3})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(edited["role"], "fallback");
    assert_eq!(
        edited["dispatch"],
        json!({"default":{"enabled":true,"role":"fallback"},"tx":{"enabled":true,"role":"normal"}})
    );
    assert_eq!(edited["fingerprint"], created[1]["fingerprint"]);
    let (status, _, error) = call(
        &app,
        Method::PATCH,
        &path,
        Some(&cookie),
        Some(json!({"role":"primary"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"]["code"], "bad_request");
    let (_, _, list) = call(&app, Method::GET, "/web/api/sources", Some(&cookie), None).await;
    assert_eq!(list["items"][0]["source"]["role"], "fallback");
    // 列表按随机编号排列，不能按创建先后取下标。
    let listed = list["items"][0]["instances"]
        .as_array()
        .unwrap()
        .iter()
        .find(|instance| instance["id"] == created[1]["id"])
        .unwrap();
    assert_eq!(listed["role"], "fallback");

    let planned = |index: usize, start: serde_json::Value| {
        json!({
            "instanceId": created[index]["id"], "name": created[index]["name"], "startMs": start,
            "state": "healthy", "until": null, "successRate": null, "typicalMs": null, "samples": 0
        })
    };
    let (status, _, plan) = call(
        &app,
        Method::GET,
        "/web/api/sources/dispatch?platform=wy&quality=flac",
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        plan,
        json!({
            "platform":"wy","quality":"flac","selection":"quality","concurrency":3,"hedgeMs":250,
            "normal":[planned(0, json!(0))],"paused":[],"fallback":[planned(1, json!(null))]
        })
    );
    // QQ 音乐分区独立：乙在那里仍是主力；省略音质时用宿主默认音质。
    let (_, _, plan) = call(
        &app,
        Method::GET,
        "/web/api/sources/dispatch?platform=tx",
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(
        plan["quality"],
        json!(state.settings.snapshot().default_quality)
    );
    assert_eq!(plan["normal"].as_array().unwrap().len(), 2);
    assert_eq!(plan["fallback"], json!([]));
    let (status, _, plan) = call(
        &app,
        Method::GET,
        "/web/api/sources/dispatch?platform=kw",
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    for lane in ["normal", "paused", "fallback"] {
        assert_eq!(plan[lane], json!([]));
    }
    for query in ["", "?platform=", "?platform=W-Y", "?platform=wy&quality=hq"] {
        let (status, _, error) = call(
            &app,
            Method::GET,
            &format!("/web/api/sources/dispatch{query}"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}");
        assert_eq!(error["error"]["code"], "bad_request");
    }
    let (status, _, _) = call(
        &app,
        Method::GET,
        "/web/api/sources/dispatch?platform=wy",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    state.playback.shutdown().await;
    state.sources.shutdown().await;
}
