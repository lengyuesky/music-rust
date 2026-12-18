use std::{io, task::Poll};

use super::*;
use axum::body::{Body, Bytes, to_bytes};
use futures_util::stream;
use lxsc_proto::PROTOCOL_VERSION;
use serde_json::{Value, json};
use tower::ServiceExt as _;

use crate::{db::Db, router::RequestRegistry};

async fn fixture() -> (tempfile::TempDir, Router, Db, RequestRegistry) {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::for_test(directory.path()).await;
    let db = state.db.clone();
    let requests = state.requests.clone();
    let resolve = Arc::new(|token: &str| {
        let (id, kind) = match token {
            "source-token" => ("test-source", PluginKind::Source),
            "platform-token" => ("test-platform", PluginKind::Platform),
            "service-token" => ("test-service", PluginKind::Service),
            _ => return None,
        };
        Some(Caller {
            id: id.into(),
            kind,
        })
    });
    (directory, build(state, resolve), db, requests)
}

async fn decode_response(response: Response) -> (StatusCode, Value) {
    assert_eq!(response.headers()[h::CONTENT_TYPE], "application/json");
    let status = response.status();
    let body = to_bytes(response.into_body(), MAX_JSON_BYTES)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

async fn call(
    app: &Router,
    token: Option<&str>,
    method: Method,
    path: &str,
    body: Value,
    request_id: Option<&str>,
) -> (StatusCode, Value) {
    let mut builder = http::Request::builder()
        .method(method)
        .uri(path)
        .header(h::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        builder = builder.header(h::AUTHORIZATION, format!("Bearer {token}"));
    }
    if let Some(id) = request_id {
        builder = builder.header(header::REQUEST_ID, id);
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    decode_response(response).await
}

fn assert_error(response: (StatusCode, Value), status: StatusCode, code: &str) {
    assert_eq!(response.0, status, "{}", response.1);
    assert_eq!(response.1["error"]["code"], code);
    assert!(response.1["error"]["message"].is_string());
}

#[tokio::test]
async fn validates_all_requests_before_lookup_and_checks_plugin_kind() {
    let (_dir, app, db, _) = fixture().await;
    assert_error(
        call(&app, None, Method::GET, paths::INFO, json!(null), None).await,
        StatusCode::UNAUTHORIZED,
        "unauthorized",
    );
    assert_error(
        call(
            &app,
            Some("invalid"),
            Method::GET,
            "/missing",
            json!(null),
            None,
        )
        .await,
        StatusCode::UNAUTHORIZED,
        "unauthorized",
    );
    for (token, allowed) in [
        ("source-token", false),
        ("platform-token", false),
        ("service-token", true),
    ] {
        let (status, info) = call(
            &app,
            Some(token),
            Method::GET,
            paths::INFO,
            json!(null),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(info["protocol"], PROTOCOL_VERSION);
        assert_eq!(info["serverId"], db.server_id().await.unwrap());
        assert_eq!(info["serverName"], "lxsc");
        let settings = call(
            &app,
            Some(token),
            Method::GET,
            paths::SETTINGS,
            json!(null),
            None,
        )
        .await;
        assert_eq!(settings.0, StatusCode::OK);
        assert_eq!(settings.1["defaultQuality"], "320k");
        let users = call(
            &app,
            Some(token),
            Method::POST,
            paths::USERS_LIST,
            json!({}),
            None,
        )
        .await;
        if allowed {
            assert_eq!(users.0, StatusCode::OK);
            assert_eq!(users.1["items"].as_array().unwrap().len(), 1);
        } else {
            assert_error(users, StatusCode::FORBIDDEN, "forbidden");
        }
    }
    db.set_setting("serverName", "音乐服务").await.unwrap();
    let (_, info) = call(
        &app,
        Some("service-token"),
        Method::GET,
        paths::INFO,
        json!(null),
        None,
    )
    .await;
    assert_eq!(info["serverName"], "音乐服务");
    assert_error(
        call(
            &app,
            Some("service-token"),
            Method::POST,
            paths::INFO,
            json!({}),
            None,
        )
        .await,
        StatusCode::METHOD_NOT_ALLOWED,
        "bad_request",
    );

    let duplicates = http::Request::builder()
        .uri(paths::INFO)
        .header(h::AUTHORIZATION, "Bearer source-token")
        .header(h::AUTHORIZATION, "Bearer service-token")
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(duplicates).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(response.headers()[h::WWW_AUTHENTICATE], "Bearer");
}

#[tokio::test]
async fn storage_isolates_by_bearer_and_keeps_batch_atomic() {
    let (_dir, app, _, _) = fixture().await;
    let source = Some("source-token");
    let service = Some("service-token");
    let (status, _) = call(
        &app,
        source,
        Method::POST,
        paths::STORAGE_PUT,
        json!({
            "pluginId": "test-service", "items": [{"key": "k", "value": {"value": "source"}}]
        }),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, response) = call(
        &app,
        service,
        Method::POST,
        paths::STORAGE_GET,
        json!({"keys": ["k"]}),
        None,
    )
    .await;
    assert_eq!(response, json!({"items":{}}));
    let (_, response) = call(
        &app,
        source,
        Method::POST,
        paths::STORAGE_GET,
        json!({"keys": ["k"]}),
        None,
    )
    .await;
    assert_eq!(response["items"]["k"]["value"], "source");

    assert_error(call(&app, source, Method::POST, paths::STORAGE_PUT, json!({"items": [
        {"key": "k", "value": "not-written"}, {"key": "large", "value": "a".repeat(64 * 1024)}
    ]}), None).await, StatusCode::UNPROCESSABLE_ENTITY, "limit_exceeded");
    let (status, response) = call(
        &app,
        source,
        Method::POST,
        paths::STORAGE_LIST,
        json!({"prefix": "", "limit": 20}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        response["items"],
        json!([{"key":"k", "value":{"value":"source"}}])
    );
    let (status, _) = call(
        &app,
        source,
        Method::POST,
        paths::STORAGE_DELETE,
        json!({"keys": ["k"]}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, response) = call(
        &app,
        source,
        Method::POST,
        paths::STORAGE_GET,
        json!({"keys": ["k"]}),
        None,
    )
    .await;
    assert_eq!(response, json!({"items":{}}));
}

#[tokio::test]
async fn preparation_requires_an_active_id_for_the_same_plugin() {
    let (_dir, app, _, requests) = fixture().await;
    let token = Some("service-token");
    let active = requests.register(
        "test-service",
        Method::HEAD,
        HeaderMap::new(),
        "127.0.0.1".parse().unwrap(),
        false,
    );
    let other = requests.register(
        "other-service",
        Method::HEAD,
        HeaderMap::new(),
        "127.0.0.1".parse().unwrap(),
        false,
    );
    for path in [paths::PLAYBACK_PREPARE, paths::COVER_PREPARE] {
        assert_error(
            call(&app, token, Method::POST, path, json!({}), None).await,
            StatusCode::BAD_REQUEST,
            "bad_request",
        );
        assert_error(
            call(
                &app,
                token,
                Method::POST,
                path,
                json!({}),
                Some(&other.context.id),
            )
            .await,
            StatusCode::BAD_REQUEST,
            "bad_request",
        );
        assert_error(
            call(
                &app,
                token,
                Method::POST,
                path,
                json!({}),
                Some(&active.context.id),
            )
            .await,
            StatusCode::BAD_REQUEST,
            "bad_request",
        );
    }
    assert_error(
        call(
            &app,
            Some("source-token"),
            Method::GET,
            paths::INFO,
            json!(null),
            Some(&active.context.id),
        )
        .await,
        StatusCode::BAD_REQUEST,
        "bad_request",
    );
    let id = active.context.id.clone();
    drop(active);
    assert_error(
        call(
            &app,
            token,
            Method::POST,
            paths::PLAYBACK_PREPARE,
            json!({}),
            Some(&id),
        )
        .await,
        StatusCode::BAD_REQUEST,
        "bad_request",
    );
}

fn h5_endpoint(path: &str) -> bool {
    [
        "/v1/host/library/",
        "/v1/host/playlists/",
        "/v1/host/stars/",
        "/v1/host/ratings/",
        "/v1/host/queue/",
        "/v1/host/history/",
    ]
    .iter()
    .any(|prefix| path.starts_with(prefix))
        || matches!(path, paths::PLAYBACK_REPORT | paths::PLAYBACK_NOW_PLAYING)
}

// 只在测试枚举协议端点，生产路由必须由各领域显式登记。
fn protocol_endpoints() -> Vec<(Method, &'static str)> {
    macro_rules! endpoints {
        ($(($name:ident, $method:ident, $path:ident, $request:ty, $reply:ty)),+ $(,)?) => {
            vec![$((Method::$method, paths::$path)),+]
        };
    }
    lxsc_proto::for_each_host_endpoint!(endpoints)
}

#[tokio::test]
async fn every_protocol_endpoint_reaches_its_registered_handler() {
    let (_dir, app, _, requests) = fixture().await;
    let active = requests.register(
        "test-service",
        Method::HEAD,
        HeaderMap::new(),
        "127.0.0.1".parse().unwrap(),
        false,
    );
    let endpoints = protocol_endpoints();
    assert_eq!(endpoints.len(), 49);
    for (method, path) in endpoints {
        let body = match path {
            paths::STORAGE_GET | paths::STORAGE_DELETE => json!({"keys": []}),
            paths::STORAGE_PUT => json!({"items": []}),
            paths::STORAGE_LIST => json!({"prefix": "", "limit": 256}),
            paths::AUTH_VERIFY => {
                json!({"method": "password", "username": "admin", "password": "test-admin-password"})
            }
            paths::USERS_GET => json!({"userId": 1}),
            paths::USERS_LIST => json!({}),
            paths::CATALOG_SONGLIST_TAGS => json!({"platform":"wy"}),
            // 未实现的能力不得因请求体缺少字段而变成 JSON 格式错误。
            _ => json!(null),
        };
        let request_id = matches!(path, paths::PLAYBACK_PREPARE | paths::COVER_PREPARE)
            .then_some(active.context.id.as_str());
        let response = call(
            &app,
            Some("service-token"),
            method.clone(),
            path,
            body,
            request_id,
        )
        .await;
        assert_ne!(
            response.1["error"]["code"], "not_found",
            "{method} {path} 不应落入未知路径兜底：{}",
            response.1
        );
        match path {
            paths::INFO => {
                assert_eq!(response.0, StatusCode::OK);
                assert_eq!(response.1["protocol"], PROTOCOL_VERSION);
                assert_eq!(response.1["serverName"], "lxsc");
            }
            paths::SETTINGS => {
                assert_eq!(response.0, StatusCode::OK);
                assert_eq!(response.1["searchLimit"], 20);
            }
            paths::AUTH_VERIFY | paths::USERS_GET => {
                assert_eq!(response.0, StatusCode::OK);
                assert_eq!(response.1["user"]["name"], "admin");
            }
            paths::USERS_LIST => {
                assert_eq!(response.0, StatusCode::OK);
                assert_eq!(response.1["items"].as_array().unwrap().len(), 1);
            }
            paths::STORAGE_GET => {
                assert_eq!(response, (StatusCode::OK, json!({"items": {}})));
            }
            paths::STORAGE_PUT | paths::STORAGE_DELETE => {
                assert_eq!(response, (StatusCode::OK, json!({})));
            }
            paths::STORAGE_LIST => {
                assert_eq!(
                    response,
                    (StatusCode::OK, json!({"items": [], "nextCursor": null}))
                );
            }
            paths::CATALOG_SONGLIST_TAGS => {
                assert_eq!(response.0, StatusCode::OK);
                assert_eq!(
                    response.1,
                    json!({"sorts": [], "hotTags": [], "categories": []})
                );
            }
            _ if path.starts_with("/v1/host/catalog/") || h5_endpoint(path) => {
                assert_error(response, StatusCode::BAD_REQUEST, "bad_request");
            }
            paths::PLAYBACK_PREPARE | paths::COVER_PREPARE => {
                assert_error(response, StatusCode::BAD_REQUEST, "bad_request")
            }
            _ => assert_error(response, StatusCode::NOT_FOUND, "unsupported"),
        }
    }
}

#[tokio::test]
async fn unsupported_handlers_do_not_read_or_validate_the_body() {
    let (_dir, app, _, requests) = fixture().await;
    let active = requests.register(
        "test-service",
        Method::GET,
        HeaderMap::new(),
        "127.0.0.1".parse().unwrap(),
        false,
    );
    for (method, path) in protocol_endpoints() {
        if path.starts_with("/v1/host/catalog/")
            || h5_endpoint(path)
            || matches!(
                path,
                paths::INFO
                    | paths::SETTINGS
                    | paths::AUTH_VERIFY
                    | paths::USERS_GET
                    | paths::USERS_LIST
                    | paths::PLAYBACK_PREPARE
                    | paths::COVER_PREPARE
                    | paths::STORAGE_GET
                    | paths::STORAGE_PUT
                    | paths::STORAGE_DELETE
                    | paths::STORAGE_LIST
            )
        {
            continue;
        }
        let body = Body::from_stream(stream::poll_fn(
            |_| -> Poll<Option<Result<Bytes, io::Error>>> {
                panic!("未实现的宿主能力不应读取请求正文");
            },
        ));
        let mut request = http::Request::builder()
            .method(method)
            .uri(path)
            .header(h::AUTHORIZATION, "Bearer service-token")
            .header(h::CONTENT_TYPE, "application/json")
            .header(h::CONTENT_LENGTH, (MAX_JSON_BYTES + 1).to_string());
        if matches!(path, paths::PLAYBACK_PREPARE | paths::COVER_PREPARE) {
            request = request.header(header::REQUEST_ID, active.context.id.as_str());
        }
        let response = app
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        assert_error(
            decode_response(response).await,
            StatusCode::NOT_FOUND,
            "unsupported",
        );
    }
}

#[tokio::test]
async fn named_extractors_use_only_verified_extensions_and_allow_optional_context() {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::for_test(directory.path()).await;
    let (mut parts, _) = http::Request::new(Body::empty()).into_parts();
    let error = CallingPlugin::from_request_parts(&mut parts, &state)
        .await
        .err()
        .expect("没有鉴权扩展时必须拒绝调用方提取");
    let response = error.into_response();
    assert_eq!(response.headers()[h::WWW_AUTHENTICATE], "Bearer");
    assert_error(
        decode_response(response).await,
        StatusCode::UNAUTHORIZED,
        "unauthorized",
    );
    let error = <ClientRequestContext as FromRequestParts<AppState>>::from_request_parts(
        &mut parts, &state,
    )
    .await
    .err()
    .expect("缺少关联时必须拒绝必选客户端上下文提取");
    assert_error(
        decode_response(error.into_response()).await,
        StatusCode::BAD_REQUEST,
        "bad_request",
    );
    assert!(
        <Option<ClientRequestContext> as FromRequestParts<AppState>>::from_request_parts(
            &mut parts, &state,
        )
        .await
        .unwrap()
        .is_none()
    );

    let caller = Arc::new(Caller {
        id: "test-service".into(),
        kind: PluginKind::Service,
    });
    let mut headers = HeaderMap::new();
    headers.insert(h::RANGE, http::HeaderValue::from_static("bytes=10-"));
    let active = state.requests.register(
        &caller.id,
        Method::HEAD,
        headers,
        "198.51.100.2".parse().unwrap(),
        true,
    );
    parts.extensions.insert(caller.clone());
    parts.extensions.insert(active.context.clone());
    let extracted = CallingPlugin::from_request_parts(&mut parts, &state)
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&extracted.0, &caller));
    let context = <ClientRequestContext as FromRequestParts<AppState>>::from_request_parts(
        &mut parts, &state,
    )
    .await
    .unwrap();
    assert!(Arc::ptr_eq(&context.0, &active.context));
    assert_eq!(context.0.method, Method::HEAD);
    assert_eq!(context.0.headers[h::RANGE], "bytes=10-");
    assert_eq!(context.0.client_ip.to_string(), "198.51.100.2");
    assert!(context.0.secure);
    let optional =
        <Option<ClientRequestContext> as FromRequestParts<AppState>>::from_request_parts(
            &mut parts, &state,
        )
        .await
        .unwrap()
        .unwrap();
    assert!(Arc::ptr_eq(&optional.0, &active.context));
}

#[tokio::test]
async fn authentication_context_is_optional_but_supplied_ids_must_be_active() {
    let (_dir, app, _, requests) = fixture().await;
    let active = requests.register(
        "test-service",
        Method::GET,
        HeaderMap::new(),
        "127.0.0.1".parse().unwrap(),
        false,
    );
    for request_id in [None, Some(active.context.id.as_str())] {
        assert_error(
            call(
                &app,
                Some("service-token"),
                Method::POST,
                paths::AUTH_VERIFY,
                json!(null),
                request_id,
            )
            .await,
            StatusCode::BAD_REQUEST,
            "bad_request",
        );
    }
    let id = active.context.id.clone();
    drop(active);
    assert_error(
        call(
            &app,
            Some("service-token"),
            Method::POST,
            paths::AUTH_VERIFY,
            json!(null),
            Some(&id),
        )
        .await,
        StatusCode::BAD_REQUEST,
        "bad_request",
    );
}
