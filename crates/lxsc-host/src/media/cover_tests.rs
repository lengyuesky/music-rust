use axum::body::to_bytes;
use lxsc_proto::host::{CoverPrepareRequest, CoverTarget};

use super::*;
use crate::coverart::tests::{seed_cover, seed_users};

#[tokio::test]
async fn 上传封面处理head条件请求和安全缓存头() {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::for_test(directory.path()).await;
    seed_users(&state.db).await;
    seed_cover(&state.db, true).await;
    let target = CoverTarget::Cover {
        cover_id: "uploaded".into(),
    };
    let response = serve_cover(
        &state,
        2,
        &target,
        None,
        &Method::GET,
        &HeaderMap::new(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[h::ETAG], "\"uploaded\"");
    assert_eq!(response.headers()[h::CACHE_CONTROL], "private, no-cache");
    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
    assert_eq!(
        response.headers()["content-security-policy"],
        "default-src 'none'; sandbox"
    );
    let modified = response.headers()[h::LAST_MODIFIED].clone();
    let length = response.headers()[h::CONTENT_LENGTH].clone();
    let body = to_bytes(response.into_body(), 8 << 20).await.unwrap();
    assert!(!body.is_empty());
    let head = serve_cover(
        &state,
        2,
        &target,
        None,
        &Method::HEAD,
        &HeaderMap::new(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(head.headers()[h::CONTENT_LENGTH], length);
    assert!(
        to_bytes(head.into_body(), 8 << 20)
            .await
            .unwrap()
            .is_empty()
    );
    for method in [Method::GET, Method::HEAD] {
        for validator in [
            "\"uploaded\"",
            "W/\"uploaded\"",
            "\"other\", W/\"uploaded\"",
            "*",
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(h::IF_NONE_MATCH, HeaderValue::from_str(validator).unwrap());
            let response = serve_cover(&state, 2, &target, None, &method, &headers, None)
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
            assert!(!response.headers().contains_key(h::CONTENT_LENGTH));
            assert!(
                to_bytes(response.into_body(), 8 << 20)
                    .await
                    .unwrap()
                    .is_empty()
            );
        }
    }
    let mut headers = HeaderMap::new();
    headers.insert(h::IF_MODIFIED_SINCE, modified);
    assert_eq!(
        serve_cover(&state, 2, &target, None, &Method::GET, &headers, None)
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_MODIFIED
    );
    headers.insert(
        h::IF_NONE_MATCH,
        HeaderValue::from_static("\"not-current\""),
    );
    assert_eq!(
        serve_cover(&state, 2, &target, None, &Method::GET, &headers, None)
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn 歌单换回较早上传的封面后仅凭修改日期仍须返回新绑定图片() {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::for_test(directory.path()).await;
    seed_users(&state.db).await;
    seed_cover(&state.db, true).await;
    state
        .db
        .main_write_tx(|tx| {
            tx.execute(
                "INSERT INTO playlist_covers(id, user_id, content_type, data, created_at)
                 SELECT 'earlier', user_id, content_type, ?1, created_at - 2000
                 FROM playlist_covers WHERE id = 'uploaded'",
                [&crate::coverart::tests::png(8, 12)[..]],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let owner = state.db.cover_actor(1).await.unwrap().unwrap();
    let read = async |id: &str| state.db.read_cover(id, owner).await.unwrap().unwrap();
    let earlier = read("earlier").await;
    let recent = read("uploaded").await;
    assert_eq!(recent.created_at - earlier.created_at, 2000);
    assert_ne!(recent.data, earlier.data);

    let target = CoverTarget::Playlist {
        playlist_id: "pl-test".into(),
    };
    let get = async |headers: &HeaderMap| {
        serve_cover(&state, 2, &target, None, &Method::GET, headers, None)
            .await
            .unwrap()
    };
    let mut headers = HeaderMap::new();
    let first = get(&headers).await;
    let etag = first.headers()[h::ETAG].clone();
    assert_eq!(
        to_bytes(first.into_body(), 8 << 20).await.unwrap(),
        recent.data
    );
    state
        .library
        .update(lxsc_proto::host::PlaylistsUpdateRequest {
            user_id: 1,
            id: "pl-test".into(),
            name: None,
            comment: None,
            public: None,
            cover_id: Some(earlier.id),
        })
        .await
        .unwrap();

    // 模拟升级前缓存了上一张图上传时间的客户端。
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_millis(recent.created_at as u64);
    headers.insert(
        h::IF_MODIFIED_SINCE,
        HeaderValue::from_str(&httpdate::fmt_http_date(time)).unwrap(),
    );
    let dated = get(&headers).await;
    assert_eq!(dated.status(), StatusCode::OK);
    assert!(!dated.headers().contains_key(h::LAST_MODIFIED));
    let current = dated.headers()[h::ETAG].clone();
    assert_ne!(current, etag);
    assert_eq!(
        to_bytes(dated.into_body(), 8 << 20).await.unwrap(),
        earlier.data
    );
    headers.insert(h::IF_NONE_MATCH, etag);
    assert_eq!(get(&headers).await.status(), StatusCode::OK);
    headers.insert(h::IF_NONE_MATCH, current);
    assert_eq!(get(&headers).await.status(), StatusCode::NOT_MODIFIED);
}

#[tokio::test]
async fn 票据交付重新检查公开权限且票据消费一次() {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::for_test(directory.path()).await;
    seed_users(&state.db).await;
    seed_cover(&state.db, true).await;
    let ticket = state
        .covers
        .prepare(
            "cover-service",
            CoverPrepareRequest {
                user_id: 2,
                target: CoverTarget::Playlist {
                    playlist_id: "pl-test".into(),
                },
                size: None,
            },
        )
        .await
        .unwrap();
    state
        .db
        .main_write_tx(|tx| {
            tx.execute("UPDATE playlists SET public = 0 WHERE id = 'pl-test'", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let active = state.requests.register(
        "cover-service",
        Method::GET,
        HeaderMap::new(),
        "127.0.0.1".parse().unwrap(),
        false,
    );
    let response = deliver_cover(
        &state,
        DeliveryRequest {
            ticket: ticket.clone(),
            client_request: active.context.clone(),
            disposition: None,
        },
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let again = deliver_cover(
        &state,
        DeliveryRequest {
            ticket,
            client_request: active.context.clone(),
            disposition: None,
        },
    )
    .await;
    assert_eq!(again.status(), StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn 歌单无上传图时用首个本地曲目并支持六类目标() {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::for_test(directory.path()).await;
    // 这里只验证首选地址的跳转；自定义双地址与抓取回落在联调和曲库测试覆盖。
    state
        .settings
        .update(
            serde_json::json!({"customCoverURL": ""})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await
        .unwrap();
    seed_users(&state.db).await;
    let track = serde_json::json!({"id":"tr-wy-local","platform":"wy","key":"local","name":"测试曲目","artists":[{"name":"歌手"}],"album":null,"durationMs":1,"cover":"http://1.1.1.1/cover","qualities":[],"extra":{}}).to_string();
    state.db.main_write_tx(move |tx| {
        tx.execute("INSERT INTO tracks(id, platform, key, name, artists, duration_ms, json, updated_at) VALUES ('tr-wy-local','wy','local','测试曲目','歌手',1,?1,0)", [track])?;
        tx.execute_batch("INSERT INTO playlists(id,user_id,name,public,created_at,updated_at) VALUES ('pl-first',1,'首曲',1,0,0),('pl-empty',1,'空歌单',1,0,0);
            INSERT INTO playlist_tracks(playlist_id,position,track_id) VALUES ('pl-first',0,'tr-wy-not-stored'),('pl-first',1,'tr-wy-local');")?;
        Ok(())
    }).await.unwrap();
    let album = serde_json::from_value(serde_json::json!({"album":{"platform":"wy","id":"a","name":"专辑","artist":"歌手","cover":"http://1.1.1.1/album"}})).unwrap();
    let artist = serde_json::from_value(serde_json::json!({"artist":{"platform":"wy","id":"a","name":"歌手","avatar":"http://1.1.1.1/artist"}})).unwrap();
    for (target, location) in [
        (
            CoverTarget::Track {
                track_id: "tr-wy-local".into(),
            },
            "http://1.1.1.1/cover",
        ),
        (
            CoverTarget::Playlist {
                playlist_id: "pl-first".into(),
            },
            "http://1.1.1.1/cover",
        ),
        (album, "http://1.1.1.1/album"),
        (artist, "http://1.1.1.1/artist"),
    ] {
        let response = serve_cover(
            &state,
            2,
            &target,
            None,
            &Method::GET,
            &HeaderMap::new(),
            None,
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(response.headers()[h::LOCATION], location);
        assert_eq!(
            response.headers()[h::CACHE_CONTROL],
            "private, max-age=86400"
        );
    }
    let board = serve_cover(
        &state,
        2,
        &CoverTarget::Board {
            board_id: "lb-wy-top".into(),
        },
        Some(64),
        &Method::GET,
        &HeaderMap::new(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(board.status(), StatusCode::OK);
    assert_eq!(board.headers()[h::CACHE_CONTROL], "private, max-age=86400");
    let bytes = to_bytes(board.into_body(), 8 << 20).await.unwrap();
    assert_eq!(image::load_from_memory(&bytes).unwrap().width(), 64);
    let mut headers = HeaderMap::new();
    headers.insert(h::IF_NONE_MATCH, HeaderValue::from_static("*"));
    let empty = serve_cover(
        &state,
        2,
        &CoverTarget::Playlist {
            playlist_id: "pl-empty".into(),
        },
        None,
        &Method::GET,
        &headers,
        None,
    )
    .await
    .unwrap();
    assert_eq!(empty.status(), StatusCode::OK);
    assert_eq!(
        empty.headers()[h::CACHE_CONTROL],
        "private, no-store, max-age=0"
    );
    assert!(!empty.headers().contains_key(h::ETAG));
}

#[tokio::test]
async fn 私密歌单封面redirect对get_head均禁止共享缓存且不绕过权限() {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::for_test(directory.path()).await;
    seed_users(&state.db).await;
    state
        .settings
        .update(
            serde_json::json!({"customCoverURL":"", "coverMode":"redirect"})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await
        .unwrap();
    let track = serde_json::from_value(serde_json::json!({
        "id":"tr-wy-private", "platform":"wy", "key":"private", "name":"私密歌单首曲", "artists":[{"name":"歌手"}],
        "album":null, "durationMs":1_000, "cover":"http://1.1.1.1/private-cover", "qualities":[], "extra":null
    })).unwrap();
    state.db.upsert_tracks(vec![track]).await.unwrap();
    state.db.main_write_tx(|tx| {
        tx.execute_batch("INSERT INTO playlists(id,user_id,name,public,created_at,updated_at) VALUES ('pl-private',1,'私密歌单',0,0,0);
            INSERT INTO playlist_tracks(playlist_id,position,track_id) VALUES ('pl-private',0,'tr-wy-private');")?;
        Ok(())
    }).await.unwrap();
    let target = CoverTarget::Playlist {
        playlist_id: "pl-private".into(),
    };
    let mut headers = HeaderMap::new();
    headers.insert(h::IF_NONE_MATCH, HeaderValue::from_static("*"));
    for method in [Method::GET, Method::HEAD] {
        let response = serve_cover(&state, 1, &target, None, &method, &headers, None)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response.headers()[h::CACHE_CONTROL],
            "private, max-age=86400"
        );
        assert_eq!(
            response.headers()[h::LOCATION],
            "http://1.1.1.1/private-cover"
        );
        assert!(
            to_bytes(response.into_body(), 100)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            serve_cover(&state, 2, &target, None, &method, &headers, None).await,
            Err(CoverError::Forbidden)
        ));
    }

    let web = serve_cover(&state, 1, &target, None, &Method::POST, &headers, None)
        .await
        .unwrap();
    assert_eq!(web.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(web.headers()[h::ALLOW], "GET, HEAD");

    let active = state.requests.register(
        "cover-service",
        Method::POST,
        HeaderMap::new(),
        "127.0.0.1".parse().unwrap(),
        false,
    );
    let ticket = state
        .covers
        .prepare(
            "cover-service",
            CoverPrepareRequest {
                user_id: 1,
                target,
                size: None,
            },
        )
        .await
        .unwrap();
    let response = deliver_cover(
        &state,
        DeliveryRequest {
            ticket,
            client_request: active.context.clone(),
            disposition: None,
        },
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[h::CACHE_CONTROL], "private, no-store");
    assert_eq!(response.headers()["referrer-policy"], "no-referrer");
    assert_eq!(
        response.headers()[h::LOCATION],
        "http://1.1.1.1/private-cover"
    );
    assert!(
        to_bytes(response.into_body(), 100)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn fake_ip封面redirect随私网开关双向切换且head遵循同一策略() {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::for_test(directory.path()).await;
    assert!(!state.settings.snapshot().network_allow_private);
    state
        .settings
        .update(
            serde_json::json!({"customCoverURL":"", "coverMode":"redirect"})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await
        .unwrap();
    let location = "http://198.18.0.124/cover";
    let target = serde_json::from_value(serde_json::json!({
        "album": {
            "platform":"wy", "id":"fake-ip", "name":"Fake-IP 专辑", "artist":"歌手", "cover":location
        }
    }))
    .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(h::IF_NONE_MATCH, HeaderValue::from_static("*"));
    for allow_private in [false, true, false] {
        state
            .settings
            .update(
                serde_json::json!({"networkAllowPrivate":allow_private})
                    .as_object()
                    .unwrap()
                    .clone(),
            )
            .await
            .unwrap();
        for method in [Method::GET, Method::HEAD] {
            let response = serve_cover(&state, 1, &target, Some(32), &method, &headers, None)
                .await
                .unwrap();
            assert_eq!(response.headers()["referrer-policy"], "no-referrer");
            if allow_private {
                assert_eq!(response.status(), StatusCode::FOUND);
                assert_eq!(response.headers()[h::LOCATION], location);
                assert_eq!(
                    response.headers()[h::CACHE_CONTROL],
                    "private, max-age=86400"
                );
                assert!(
                    to_bytes(response.into_body(), 100)
                        .await
                        .unwrap()
                        .is_empty()
                );
            } else {
                // 即使带旧条件请求，受禁目标也只能交付无校验值且不可缓存的占位图。
                assert_eq!(response.status(), StatusCode::OK);
                assert_eq!(response.headers()[h::CONTENT_TYPE], "image/png");
                assert_eq!(
                    response.headers()[h::CACHE_CONTROL],
                    "private, no-store, max-age=0"
                );
                assert!(!response.headers().contains_key(h::LOCATION));
                assert!(!response.headers().contains_key(h::ETAG));
                let bytes = to_bytes(response.into_body(), 8 << 20).await.unwrap();
                if method == Method::GET {
                    assert_eq!(bytes, crate::coverart::placeholder(Some(32)).data);
                } else {
                    assert!(bytes.is_empty());
                }
            }
        }
    }
}

#[tokio::test]
async fn 不可读资源不会因缓存和条件请求绕过权限() {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::for_test(directory.path()).await;
    seed_users(&state.db).await;
    seed_cover(&state.db, false).await;
    let cover = CoverTarget::Cover {
        cover_id: "uploaded".into(),
    };
    let playlist = CoverTarget::Playlist {
        playlist_id: "pl-test".into(),
    };
    assert!(
        serve_cover(
            &state,
            1,
            &cover,
            None,
            &Method::GET,
            &HeaderMap::new(),
            None
        )
        .await
        .is_ok()
    );
    let mut headers = HeaderMap::new();
    headers.insert(h::IF_NONE_MATCH, HeaderValue::from_static("*"));
    assert!(matches!(
        serve_cover(&state, 2, &cover, None, &Method::GET, &headers, None).await,
        Err(CoverError::NotFound)
    ));
    assert!(matches!(
        serve_cover(&state, 2, &playlist, None, &Method::GET, &headers, None).await,
        Err(CoverError::Forbidden)
    ));
    assert!(
        serve_cover(&state, 3, &playlist, None, &Method::GET, &headers, None)
            .await
            .is_ok()
    );
}
