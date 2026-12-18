use axum::{
    body::{Body, to_bytes},
    response::IntoResponse,
};
use http::{Method, StatusCode, header};
use lxsc_proto::{
    Quality,
    host::{CoverTarget, User},
};
use tower::ServiceExt;

use crate::{
    AppState,
    coverart::tests::{seed_cover, seed_users},
};

use super::*;

fn user(id: i64) -> User {
    User {
        id,
        name: "测试用户".into(),
        is_admin: false,
        quality: Quality::K320,
        created_at: 0,
        credential_version: "v1".into(),
    }
}

#[tokio::test]
async fn 网页封面登记在web下并要求登录() {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::for_test(directory.path()).await;
    let app = crate::web::router(state.clone()).with_state(state);
    for method in [Method::GET, Method::HEAD] {
        let response = app
            .clone()
            .oneshot(
                http::Request::builder()
                    .method(method)
                    .uri("/web/api/cover?target=%7B%22trackId%22%3A%22tr-wy-test%22%7D")
                    .header(header::COOKIE, "lxsc_session=forged")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
async fn 网页业务可脱离提取器测试且不可选择别人的私有封面() {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::for_test(directory.path()).await;
    seed_users(&state.db).await;
    seed_cover(&state.db, false).await;
    let target = CoverTarget::Playlist {
        playlist_id: "pl-test".into(),
    };
    let response = cover_for_user(
        &state,
        &user(1),
        &target,
        Some(4),
        &Method::GET,
        &HeaderMap::new(),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let data = to_bytes(response.into_body(), 8 << 20).await.unwrap();
    assert_eq!(image::load_from_memory(&data).unwrap().width(), 4);
    let error = cover_for_user(
        &state,
        &user(2),
        &target,
        None,
        &Method::GET,
        &HeaderMap::new(),
    )
    .await
    .unwrap_err()
    .into_response();
    assert_eq!(error.status(), StatusCode::FORBIDDEN);
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(error.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(body["error"]["code"], "forbidden");
    let missing = cover_for_user(
        &state,
        &user(1),
        &CoverTarget::Track {
            track_id: "tr-wy-missing".into(),
        },
        None,
        &Method::GET,
        &HeaderMap::new(),
    )
    .await
    .unwrap();
    assert_eq!(missing.status(), StatusCode::OK);
    assert!(
        missing.headers()[header::CACHE_CONTROL]
            .to_str()
            .unwrap()
            .contains("no-store")
    );
}
