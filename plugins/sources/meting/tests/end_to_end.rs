#![cfg(target_os = "linux")]

use std::{
    collections::HashMap,
    fs,
    os::unix::fs::PermissionsExt as _,
    path::Path,
    sync::Mutex,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::Result;
use axum::{
    Router,
    extract::{Query, State},
    http::{Response, StatusCode},
};
use lxsc_host::{
    Host, config::Config, plugins::client::CallError, plugins::supervisor::PluginState,
};
use lxsc_proto::{
    ErrorCode, Manifest, NetworkConfig, Quality, Track, TrackMediaRequest,
    source::{LoadInstanceRequest, MusicUrlRequest},
};
use serde_json::{Value, json};
use tokio::{
    net::TcpListener,
    time::{sleep, timeout},
};

#[derive(Clone)]
struct Calls(Arc<AtomicUsize>);
fn load(base: &str, platforms: &str, token: &str, opts: &[(&str, Value)]) -> LoadInstanceRequest {
    let mut fields = serde_json::Map::new();
    fields.insert("baseUrl".into(), json!(base));
    fields.insert("platforms".into(), json!(platforms));
    fields.insert("authToken".into(), json!(token));
    for (k, v) in opts {
        fields.insert((*k).into(), v.clone());
    }
    LoadInstanceRequest {
        payload_b64: None,
        fields: fields.into_iter().collect(),
    }
}
fn music(platform: &str) -> MusicUrlRequest {
    MusicUrlRequest {
        track: Track {
            id: None,
            platform: platform.into(),
            key: "track-id".into(),
            name: "test".into(),
            artists: vec![],
            album: None,
            duration_ms: 0,
            cover: None,
            qualities: vec![],
            extra: None,
        },
        quality: Quality::K320,
    }
}
fn call_error(error: CallError) -> lxsc_proto::PluginError {
    match error {
        CallError::Remote { error, .. } => error,
        other => panic!("expected remote plugin error, got {other:?}"),
    }
}
fn stage(dir: &Path) -> Result<()> {
    let manifest: Manifest = serde_json::from_str(include_str!("../plugin.json"))?;
    manifest.validate()?;
    let folder = dir.join("plugins/sources/meting");
    let entry = folder.join(
        &manifest.entry[if cfg!(target_arch = "x86_64") {
            "linux-amd64"
        } else {
            "linux-arm64"
        }],
    );
    fs::create_dir_all(entry.parent().unwrap())?;
    fs::copy(env!("CARGO_BIN_EXE_lxsc-plugin-meting"), &entry)?;
    fs::set_permissions(&entry, fs::Permissions::from_mode(0o755))?;
    fs::write(folder.join("plugin.json"), serde_json::to_vec(&manifest)?)?;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AbMode {
    Normal,
    RateLimit429,
    LeakToken,
}

#[derive(Clone)]
struct AbState {
    mode: Arc<Mutex<AbMode>>,
    expected_token: Arc<Mutex<String>>,
    calls: Calls,
    platform: &'static str,
}

fn expected_signature(token: &str, platform: &str, kind: &str) -> &'static str {
    match (token, platform, kind) {
        ("secret-a", "netease", "url") => "2a93457d5ac3f38e47c1ba1e065548e112dc9a07",
        ("secret-a", "netease", "lrc") => "5523f21556bc9ccf10b997ec256ee74e2cbf6ce0",
        ("secret-a", "netease", "pic") => "341a16a4bb3ef6ba50cc30b1ac98dc2d3d7a53fc",
        ("secret-a2", "netease", "url") => "367013ae73e5f447b95a4a008524f507a484241b",
        ("secret-a2", "netease", "lrc") => "2cfe0fea87c1d6771e1952fe06d3ef419c22c69e",
        ("secret-a2", "netease", "pic") => "c4a0278f5d112eab6187afc2ce4a064e4b60a092",
        ("secret-b", "netease", "url") => "a839d2c320cf9f5946f6bb230f1264c58e29a90c",
        ("secret-b", "tencent", "url") => "5ca8d176be2a26d0c97b634b5b7e6e47aa494990",
        ("secret-b", "kuwo", "url") => "4f37d85bb05c1b311ca786a0442e1114e7beae18",
        _ => "invalid",
    }
}

async fn ab_root(
    State(state): State<AbState>,
    Query(query): Query<HashMap<String, String>>,
) -> Response<String> {
    state.calls.0.fetch_add(1, Ordering::SeqCst);
    let mode = *state.mode.lock().unwrap();
    if !query.contains_key("type") {
        return Response::builder()
            .status(StatusCode::FOUND)
            .header("location", "/meting/")
            .body(String::new())
            .unwrap();
    }
    if mode == AbMode::RateLimit429 {
        return Response::builder()
            .status(StatusCode::TOO_MANY_REQUESTS)
            .header("retry-after", "30")
            .body(String::new())
            .unwrap();
    }
    let kind = query["type"].as_str();
    let platform = query["server"].as_str();
    let token = state.expected_token.lock().unwrap().clone();
    let signature = query
        .get(state.platform)
        .or_else(|| query.get("auth"))
        .or_else(|| query.get("token"));
    let expected = expected_signature(&token, platform, kind);
    if signature.map(String::as_str) != Some(expected) {
        return Response::builder()
            .status(StatusCode::UNAUTHORIZED)
            .body(String::new())
            .unwrap();
    }
    match mode {
        AbMode::LeakToken => Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "application/json")
            .body(format!(r#"{{"url":"https://{token}.invalid/song.mp3"}}"#))
            .unwrap(),
        AbMode::Normal if state.platform == "auth" && kind == "url" => Response::builder()
            .status(StatusCode::FOUND)
            .header("location", "https://cdn-a.invalid/song.flac")
            .body(String::new())
            .unwrap(),
        AbMode::Normal if state.platform == "auth" && kind == "pic" => Response::builder()
            .status(StatusCode::FOUND)
            .header("location", "https://cdn-a.invalid/cover.jpg")
            .body(String::new())
            .unwrap(),
        AbMode::Normal if state.platform == "auth" && kind == "lrc" => Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "application/json")
            .body(r#"{"lyric":"[00:00.00]主歌词","tlyric":"[00:00.00]译文"}"#.into())
            .unwrap(),
        AbMode::Normal => Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "application/json")
            .body(r#"{"code":200,"data":{"url":"https://cdn-b.invalid/song.mp3","br":128}}"#.into())
            .unwrap(),
        AbMode::RateLimit429 => unreachable!(),
    }
}

async fn ab_fixture(
    platform: &'static str,
) -> Result<(String, AbState, tokio::task::JoinHandle<()>)> {
    let state = AbState {
        mode: Arc::new(Mutex::new(AbMode::Normal)),
        expected_token: Arc::new(Mutex::new(if platform == "auth" {
            "secret-a".into()
        } else {
            "secret-b".into()
        })),
        calls: Calls(Arc::new(AtomicUsize::new(0))),
        platform,
    };
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let app = Router::new()
        .route("/meting", axum::routing::get(ab_root))
        .route("/meting/", axum::routing::get(ab_root))
        .with_state(state.clone());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Ok((format!("http://{addr}/meting",), state, task))
}

#[tokio::test]
async fn real_host_runs_two_dynamic_meting_instances() -> Result<()> {
    let (base_a, state_a, task_a) = ab_fixture("auth").await?;
    let (base_b, _state_b, task_b) = ab_fixture("token").await?;
    let dir = tempfile::Builder::new()
        .prefix("meting-full-")
        .tempdir_in("/tmp")?;
    stage(dir.path())?;
    let host = Host::start(Config {
        listen: "127.0.0.1:0".into(),
        data_dir: dir.path().into(),
        admin_password: "integration-test-password".into(),
        ..Config::default()
    })
    .await?;
    let result: Result<()> = async {
        timeout(Duration::from_secs(15), async {
            loop {
                if host
                    .supervisor()
                    .status("meting")
                    .is_some_and(|s| s.state == PluginState::Ready)
                {
                    break;
                }
                sleep(Duration::from_millis(25)).await;
            }
        })
        .await?;
        let source = host.supervisor().source("meting")?;
        let a = source
            .load(
                "node-a",
                &load(
                    &base_a,
                    "wy",
                    "secret-a",
                    &[
                        ("authParam", json!("auth")),
                        ("enableLyric", json!(true)),
                        ("enablePic", json!(true)),
                        ("maxQuality", json!("flac")),
                    ],
                ),
            )
            .await?;
        assert_eq!(a.capabilities[0].platform, "wy");
        assert!(a.capabilities[0].actions.len() == 3);
        let b = source
            .load(
                "node-b",
                &load(
                    &base_b,
                    "wy,tx,kw",
                    "secret-b",
                    &[
                        ("authParam", json!("token")),
                        ("sendBr", json!(true)),
                        ("maxQuality", json!("320k")),
                    ],
                ),
            )
            .await?;
        assert_eq!(b.capabilities.len(), 3);
        assert!(b.capabilities.iter().all(|cap| cap.actions.len() == 1));
        let denied = source.music_url("node-a", &music("wy")).await.unwrap_err();
        let denied_error = call_error(denied);
        assert_eq!(denied_error.code, ErrorCode::Upstream);
        assert_eq!(denied_error.reason.as_deref(), Some("private_address"));
        assert_eq!(state_a.calls.0.load(Ordering::SeqCst), 0);

        host.supervisor()
            .set_network(NetworkConfig {
                allow_private: true,
                ..NetworkConfig::default()
            })
            .await?;
        let a_music = source.music_url("node-a", &music("wy")).await?;
        assert_eq!(a_music.url, "https://cdn-a.invalid/song.flac");
        assert_eq!(a_music.quality, None);
        let a_lyric = source
            .lyric(
                "node-a",
                &TrackMediaRequest {
                    track: music("wy").track,
                },
            )
            .await?;
        assert_eq!(a_lyric.tlyric.as_deref(), Some("[00:00.00]译文"));
        assert_eq!(
            source
                .pic(
                    "node-a",
                    &TrackMediaRequest {
                        track: music("wy").track
                    }
                )
                .await?
                .url,
            "https://cdn-a.invalid/cover.jpg"
        );
        assert_eq!(
            call_error(
                source
                    .lyric(
                        "node-b",
                        &TrackMediaRequest {
                            track: music("tx").track
                        }
                    )
                    .await
                    .unwrap_err()
            )
            .code,
            ErrorCode::Unsupported
        );
        assert_eq!(
            call_error(
                source
                    .pic(
                        "node-b",
                        &TrackMediaRequest {
                            track: music("tx").track,
                        },
                    )
                    .await
                    .unwrap_err(),
            )
            .code,
            ErrorCode::Unsupported
        );
        assert_eq!(
            source.music_url("node-b", &music("tx")).await?.quality,
            Some(Quality::K128)
        );
        assert_eq!(
            source.music_url("node-b", &music("kw")).await?.quality,
            Some(Quality::K128)
        );
        let mut high_quality = music("tx");
        high_quality.quality = Quality::Flac;
        assert_eq!(
            call_error(source.music_url("node-b", &high_quality).await.unwrap_err()).code,
            ErrorCode::NoQuality
        );

        *state_a.mode.lock().unwrap() = AbMode::RateLimit429;
        let limited = source.music_url("node-a", &music("wy")).await.unwrap_err();
        let limited_error = call_error(limited);
        assert_eq!(limited_error.code, ErrorCode::RateLimited);
        let calls_after_limit = state_a.calls.0.load(Ordering::SeqCst);
        assert!(limited_error.retry_after_ms.is_some());
        let again = source.music_url("node-a", &music("wy")).await.unwrap_err();
        assert_eq!(call_error(again).code, ErrorCode::RateLimited);
        assert_eq!(state_a.calls.0.load(Ordering::SeqCst), calls_after_limit);
        assert_eq!(
            source.music_url("node-b", &music("wy")).await?.quality,
            Some(Quality::K128)
        );

        *state_a.mode.lock().unwrap() = AbMode::Normal;
        *state_a.expected_token.lock().unwrap() = "secret-a2".into();
        source
            .load(
                "node-a",
                &load(
                    &base_a,
                    "wy",
                    "secret-a2",
                    &[
                        ("authParam", json!("auth")),
                        ("enableLyric", json!(true)),
                        ("enablePic", json!(true)),
                    ],
                ),
            )
            .await?;
        assert_eq!(
            source.music_url("node-a", &music("wy")).await?.url,
            "https://cdn-a.invalid/song.flac"
        );
        *state_a.mode.lock().unwrap() = AbMode::LeakToken;
        let leak = source.music_url("node-a", &music("wy")).await.unwrap_err();
        let leak_error = call_error(leak);
        assert_eq!(leak_error.code, ErrorCode::InvalidResponse);
        assert!(!leak_error.message.contains("secret-a2"));
        assert!(!leak_error.message.contains("http"));
        source.unload("node-a").await?;
        assert_eq!(
            call_error(source.music_url("node-a", &music("wy")).await.unwrap_err()).code,
            ErrorCode::InstanceNotLoaded
        );
        assert_eq!(
            source.music_url("node-b", &music("wy")).await?.quality,
            Some(Quality::K128)
        );
        Ok(())
    }
    .await;
    host.shutdown().await?;
    task_a.abort();
    task_b.abort();
    result
}
