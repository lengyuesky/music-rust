use std::sync::Arc;

use axum::{
    body::{Body, to_bytes},
    response::Response,
};
use http::{HeaderMap, Method, StatusCode, header as h};
use lxsc_proto::{PluginKind, header, path::host as paths};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::{
    AppState,
    coverart::{
        CoverError,
        tests::{seed_cover, seed_users},
    },
    plugins::supervisor::Caller,
};

async fn call(app: &axum::Router, body: Value, id: Option<&str>) -> Response {
    let mut request = http::Request::builder()
        .method(Method::POST)
        .uri(paths::COVER_PREPARE)
        .header(h::AUTHORIZATION, "Bearer service-token")
        .header(h::CONTENT_TYPE, "application/json");
    if let Some(id) = id {
        request = request.header(header::REQUEST_ID, id);
    }
    app.clone()
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap()
}

fn app(state: AppState) -> axum::Router {
    super::super::build(
        state,
        Arc::new(|token| {
            (token == "service-token").then(|| Caller {
                id: "cover-service".into(),
                kind: PluginKind::Service,
            })
        }),
    )
}

#[tokio::test]
async fn 活动请求才能准备封面票据且绑定调用插件() {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::for_test(directory.path()).await;
    seed_users(&state.db).await;
    let active = state.requests.register(
        "cover-service",
        Method::GET,
        HeaderMap::new(),
        "127.0.0.1".parse().unwrap(),
        false,
    );
    let response = call(
        &app(state.clone()),
        json!({"userId":1,"target":{"trackId":"tr-wy-missing"},"size":300}),
        Some(&active.context.id),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    let ticket = body["ticket"].as_str().unwrap();
    assert!(matches!(
        state.covers.consume_ticket("other", ticket),
        Err(CoverError::InvalidTicket)
    ));
    assert_eq!(
        state
            .covers
            .consume_ticket("cover-service", ticket)
            .unwrap()
            .size,
        Some(300)
    );
    assert!(matches!(
        state.covers.consume_ticket("cover-service", ticket),
        Err(CoverError::InvalidTicket)
    ));
}

#[tokio::test]
async fn 缺失伪造其他插件和已结束请求标识一律拒绝() {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::for_test(directory.path()).await;
    seed_users(&state.db).await;
    let foreign = state.requests.register(
        "other",
        Method::GET,
        HeaderMap::new(),
        "127.0.0.1".parse().unwrap(),
        false,
    );
    let expired = state.requests.register(
        "cover-service",
        Method::GET,
        HeaderMap::new(),
        "127.0.0.1".parse().unwrap(),
        false,
    );
    let expired_id = expired.context.id.clone();
    drop(expired);
    let body = json!({"userId":1,"target":{"trackId":"tr-wy-missing"}});
    let app = app(state);
    for id in [
        None,
        Some("forged"),
        Some(foreign.context.id.as_str()),
        Some(expired_id.as_str()),
    ] {
        let response = call(&app, body.clone(), id).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(body["error"]["code"], "bad_request");
    }
}

#[tokio::test]
async fn 准备票据检查_json目标用户和歌单权限() {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::for_test(directory.path()).await;
    seed_users(&state.db).await;
    seed_cover(&state.db, false).await;
    let active = state.requests.register(
        "cover-service",
        Method::GET,
        HeaderMap::new(),
        "127.0.0.1".parse().unwrap(),
        false,
    );
    let app = app(state);
    for (body, expected) in [
        (
            json!({"userId":1,"target":{"trackId":"tr-wy-ok","coverId":"uploaded"}}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"userId":1,"target":{"trackId":"invalid"}}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"userId":999,"target":{"trackId":"tr-wy-ok"}}),
            StatusCode::NOT_FOUND,
        ),
        (
            json!({"userId":2,"target":{"playlistId":"pl-test"}}),
            StatusCode::FORBIDDEN,
        ),
        (
            json!({"userId":3,"target":{"playlistId":"pl-test"}}),
            StatusCode::OK,
        ),
    ] {
        assert_eq!(
            call(&app, body, Some(&active.context.id)).await.status(),
            expected
        );
    }
}
