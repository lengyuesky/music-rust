use serde_json::json;

use super::*;
use lxsc_proto::{Manifest, source::reason};

#[test]
fn manifest_is_normal_multiple_with_nine_fields() {
    let manifest: Manifest = serde_json::from_str(include_str!("../plugin.json")).unwrap();
    manifest.validate().unwrap();
    let source = manifest.source.unwrap();
    assert_eq!(source.role, lxsc_proto::source::SourceRole::Normal);
    assert_eq!(source.instances, lxsc_proto::source::InstanceMode::Multiple);
    let instance = source.instance;
    assert!(instance.payload.is_none());
    assert_eq!(instance.fields.len(), 9);
}

#[test]
fn aliases_are_normalized_and_quality_order_is_strict() {
    for (input, expected) in [
        ("wy", "wy"),
        ("Netease", "wy"),
        ("Tencent", "tx"),
        ("KUGOU", "kg"),
        ("kuwo", "kw"),
    ] {
        assert_eq!(platform(&input.trim().to_ascii_lowercase()), Some(expected));
    }
    assert_eq!(quality("flac24bit"), Some(Quality::Flac24bit));
    assert!(Quality::K320.rank() < Quality::Flac.rank());
}

#[test]
fn hmac_test_vectors() {
    assert_eq!(
        hmac_sha1::hmac_sha1_hex(&[0x0b; 20], b"Hi There"),
        "b617318655057264e28bc0b6fb378c8ef146be00"
    );
}

#[test]
fn parses_url_shapes_and_bitrate_units_without_exceeding_request() {
    for (input, expected) in [
        (
            json!({"url":"https://audio.test/a","br":320}),
            Quality::K320,
        ),
        (
            json!({"url":"https://audio.test/a","br":320000}),
            Quality::K320,
        ),
        (
            json!({"url":"https://audio.test/a","br":"740"}),
            Quality::Flac,
        ),
        (
            json!({"url":"https://audio.test/a","br":"hi-res"}),
            Quality::Flac24bit,
        ),
    ] {
        let (_, quality) = json_url(&input).unwrap();
        assert_eq!(quality, Some(expected));
        assert!(quality.unwrap().rank() <= Quality::Flac24bit.rank());
    }
    assert_eq!(
        json_url(&json!({"data":[{"url":"https://audio.test/a","br":320000}]})),
        Some(("https://audio.test/a".into(), Some(Quality::K320)))
    );
    assert_eq!(json_url(&json!({"url":"  ","br":320})), None);
    assert_eq!(
        json_url(&json!({"url":"https://audio.test/a","br":0}))
            .unwrap()
            .1,
        None
    );
}

#[test]
fn business_codes_map_and_lrc_arrays_normalize_empty_translation() {
    for (code, expected) in [
        (401, ErrorCode::Auth),
        (403, ErrorCode::Auth),
        (429, ErrorCode::RateLimited),
        (400, ErrorCode::BadRequest),
        (422, ErrorCode::BadRequest),
        (404, ErrorCode::NotFound),
        (410, ErrorCode::NotFound),
        (503, ErrorCode::Upstream),
    ] {
        assert_eq!(business_error(&json!({"code":code})), Some(expected));
    }
    assert_eq!(
        business_error(&json!({"code":"200","url":"https://audio.test"})),
        None
    );
    let parsed = parse_lyrics(json!([{"lrc":"[00:00]line","tlyric":" "}])).unwrap();
    assert_eq!(parsed.lyric, "[00:00]line");
    assert_eq!(parsed.tlyric, None);
}

#[test]
fn redirects_disallow_downgrade_and_allow_only_interface_normalization() {
    let a = Url::parse("http://EXAMPLE.test/meting").unwrap();
    let b = Url::parse("http://example.test/meting/").unwrap();
    assert!(same_interface(&a, &b));
    let upgrade = Url::parse("https://example.test/meting/").unwrap();
    assert!(same_interface(&a, &upgrade));
    assert!(!same_interface(&upgrade, &a));
    assert!(!same_interface(
        &a,
        &Url::parse("http://other.test/meting").unwrap()
    ));
}

#[test]
fn private_address_reason_is_stable() {
    let error = map_outbound(OutboundError::PrivateAddress);
    assert_eq!(error.reason.as_deref(), Some(reason::PRIVATE_ADDRESS));
}

#[test]
fn empty_url_is_not_found() {
    assert_eq!(json_url(&json!({"url":""})), None);
}

#[tokio::test]
async fn injected_executor_drives_public_instance_methods() {
    use axum::{Router, extract::Query, routing::get};
    use lxsc_plugin_sdk::OutboundClient;
    use lxsc_proto::{NetworkConfig, Track};
    use std::collections::HashMap;

    async fn upstream(Query(query): Query<HashMap<String, String>>) -> String {
        match query.get("type").map(String::as_str) {
            Some("lrc") => r#"{"lyric":"[00:00.00]line","tlyric":" "}"#.into(),
            Some("pic") => "https://cdn.invalid/cover.jpg".into(),
            _ => r#"{"url":"https://cdn.invalid/song.mp3","br":"128k"}"#.into(),
        }
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/meting", get(upstream)))
            .await
            .unwrap();
    });
    let plugin = MetingPlugin::default();
    let fields = [
        ("baseUrl".into(), format!("http://{addr}/meting").into()),
        ("platforms".into(), "wy".into()),
        ("enableLyric".into(), true.into()),
        ("enablePic".into(), true.into()),
    ]
    .into_iter()
    .collect();
    plugin
        .load_instance(
            "local",
            LoadInstanceRequest {
                payload_b64: None,
                fields,
            },
        )
        .unwrap();
    let client = OutboundClient::new(&NetworkConfig {
        allow_private: true,
        ..NetworkConfig::default()
    })
    .unwrap();
    let track = Track {
        id: None,
        platform: "wy".into(),
        key: "track-id".into(),
        name: "test".into(),
        artists: vec![],
        album: None,
        duration_ms: 0,
        cover: None,
        qualities: vec![],
        extra: None,
    };
    let send = |request, options| client.execute_with_options(request, options);
    let music = plugin
        .music_url_with(
            "local",
            MusicUrlRequest {
                track: track.clone(),
                quality: Quality::K320,
            },
            send,
        )
        .await
        .unwrap();
    assert_eq!(music.quality, Some(Quality::K128));
    let lyrics = plugin
        .lyric_with(
            "local",
            TrackMediaRequest {
                track: track.clone(),
            },
            send,
        )
        .await
        .unwrap();
    assert_eq!(lyrics.lyric, "[00:00.00]line");
    assert_eq!(lyrics.tlyric, None);
    let pic = plugin
        .pic_with(
            "local",
            TrackMediaRequest {
                track: track.clone(),
            },
            send,
        )
        .await
        .unwrap();
    assert_eq!(pic.url, "https://cdn.invalid/cover.jpg");
    plugin.unload_instance("local");
    assert_eq!(
        plugin
            .music_url_with(
                "local",
                MusicUrlRequest {
                    track,
                    quality: Quality::K128,
                },
                send,
            )
            .await
            .unwrap_err()
            .code,
        ErrorCode::InstanceNotLoaded
    );
    task.abort();
}

#[test]
fn optional_nulls_use_defaults_and_required_base_url_does_not() {
    let plugin = MetingPlugin::default();
    let fields = [
        ("baseUrl".into(), "https://api.test/meting".into()),
        ("platforms".into(), Value::Null),
        ("maxQuality".into(), Value::Null),
        ("authParam".into(), Value::Null),
        ("authToken".into(), Value::Null),
        ("sendBr".into(), Value::Null),
        ("enableLyric".into(), Value::Null),
        ("enablePic".into(), Value::Null),
        ("insecure".into(), Value::Null),
    ]
    .into_iter()
    .collect();
    let loaded = plugin
        .load_instance(
            "defaults",
            LoadInstanceRequest {
                payload_b64: None,
                fields,
            },
        )
        .unwrap();
    assert_eq!(loaded.capabilities.len(), 2);
    assert!(
        loaded
            .capabilities
            .iter()
            .all(|cap| cap.actions == vec![SourceAction::MusicUrl])
    );
    assert!(
        plugin
            .load_instance(
                "missing",
                LoadInstanceRequest {
                    payload_b64: None,
                    fields: [("baseUrl".into(), Value::Null)].into_iter().collect(),
                },
            )
            .is_err()
    );
}

#[test]
fn service_unavailable_reason_and_pause_follow_retry_after() {
    let instance = Instance {
        base: Url::parse("https://api.test/meting").unwrap(),
        platforms: ["wy".into()].into_iter().collect(),
        max: Quality::K320,
        send_br: false,
        token: String::new(),
        auth_param: "auth".into(),
        lyric: false,
        pic: false,
        insecure: false,
        paused_until: Mutex::new(None),
    };
    let no_retry = status_error(&StatusCode::SERVICE_UNAVAILABLE, None, &instance).unwrap_err();
    assert_eq!(no_retry.code, ErrorCode::Upstream);
    assert_eq!(
        no_retry.reason.as_deref(),
        Some(reason::SERVICE_UNAVAILABLE)
    );
    assert_eq!(no_retry.retry_after_ms, None);
    assert!(instance.paused_until.lock().unwrap().is_none());

    let retry = header::HeaderValue::from_static("30");
    let with_retry =
        status_error(&StatusCode::SERVICE_UNAVAILABLE, Some(&retry), &instance).unwrap_err();
    assert_eq!(with_retry.code, ErrorCode::Upstream);
    assert_eq!(
        with_retry.reason.as_deref(),
        Some(reason::SERVICE_UNAVAILABLE)
    );
    assert_eq!(with_retry.retry_after_ms, Some(30_000));
    let blocked = MetingPlugin::default().check(&instance, "wy", "track", None, false);
    assert_eq!(blocked.unwrap_err().code, ErrorCode::Upstream);
}

#[test]
fn whitespace_body_is_not_found_after_json_parse_failure() {
    let instance = Instance {
        base: Url::parse("https://api.test/meting").unwrap(),
        platforms: HashSet::new(),
        max: Quality::K320,
        send_br: false,
        token: String::new(),
        auth_param: "auth".into(),
        lyric: false,
        pic: false,
        insecure: false,
        paused_until: Mutex::new(None),
    };
    let response = OutboundResponse {
        status: StatusCode::OK,
        headers: header::HeaderMap::new(),
        url: instance.base.clone(),
        body: " \n\t".into(),
    };
    let error = MetingPlugin::default()
        .parse_response(response, &instance, "url")
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::NotFound);
}
#[test]
fn body_size_errors_are_invalid_responses() {
    assert_eq!(
        map_outbound(OutboundError::BodyTooLarge(1)).code,
        ErrorCode::InvalidResponse
    );
}

#[test]
fn custom_query_and_auth_signing_are_stable() {
    let instance = Instance {
        base: Url::parse("https://api.test/meting/?custom=keep&server=old").unwrap(),
        platforms: HashSet::new(),
        max: Quality::Flac,
        send_br: true,
        token: "secret".into(),
        auth_param: "auth".into(),
        lyric: false,
        pic: false,
        insecure: false,
        paused_until: Mutex::new(None),
    };
    let url = instance.url("wy", "url", "track", Some("320"));
    let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(query["custom"], "keep");
    assert_eq!(query["br"], "320");
    assert_eq!(
        query["auth"],
        hmac_sha1::hmac_sha1_hex(b"secret", b"neteaseurltrack")
    );
}

#[tokio::test]
async fn local_axum_upstream_is_reachable_through_outbound_client() {
    use axum::{Router, routing::get};
    use lxsc_plugin_sdk::OutboundClient;
    use lxsc_proto::NetworkConfig;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route("/", get(|| async { "fixture" })),
        )
        .await
        .unwrap();
    });
    let client = OutboundClient::new(&NetworkConfig {
        allow_private: true,
        ..NetworkConfig::default()
    })
    .unwrap();
    let request = Request::new(Method::GET, Url::parse(&format!("http://{addr}/")).unwrap());
    let response = client
        .execute_with_options(
            request,
            OutboundRequestOptions {
                max_redirects: 0,
                return_last_redirect: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(response.body.as_ref(), b"fixture".as_slice());
    task.abort();
}
