#![cfg(target_os = "linux")]

use std::{env, fs, os::unix::fs::PermissionsExt as _, path::Path, time::Duration};

use anyhow::{Context as _, Result, ensure};
use axum::{Router, routing::get};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use lxsc_host::{
    Host,
    config::Config,
    plugins::{client::CallError, supervisor::PluginState},
};
use lxsc_plugin_sdk::proto::{
    ErrorCode, Manifest, NetworkConfig, Quality, Track, TrackArtist, TrackMediaRequest,
    source::{LoadInstanceRequest, MusicUrlRequest},
};
use serde_json::json;
use tokio::{
    net::TcpListener,
    task::JoinHandle,
    time::{sleep, timeout},
};

fn stage(directory: &Path) -> Result<()> {
    let manifest: Manifest = serde_json::from_str(include_str!("../plugin.json"))?;
    manifest.validate()?;
    let target = match env::consts::ARCH {
        "x86_64" => "linux-amd64",
        "aarch64" => "linux-arm64",
        other => anyhow::bail!("不支持测试架构 {other}"),
    };
    let plugin = directory.join("plugins/sources/lx");
    let entry = plugin.join(&manifest.entry[target]);
    fs::create_dir_all(entry.parent().context("入口缺少父目录")?)?;
    fs::copy(env!("CARGO_BIN_EXE_lxsc-plugin-lx"), &entry)?;
    fs::set_permissions(&entry, fs::Permissions::from_mode(0o755))?;
    fs::write(plugin.join("plugin.json"), serde_json::to_vec(&manifest)?)?;
    Ok(())
}

async fn host() -> Result<(Host, tempfile::TempDir)> {
    let directory = tempfile::Builder::new()
        .prefix("lx-e2e-")
        .tempdir_in("/tmp")?;
    stage(directory.path())?;
    let host = Host::start(Config {
        listen: "127.0.0.1:0".into(),
        data_dir: directory.path().into(),
        admin_password: "fixture-only-password".into(),
        ..Config::default()
    })
    .await?;
    timeout(Duration::from_secs(15), async {
        loop {
            if host
                .supervisor()
                .status("lx")
                .is_some_and(|status| status.state == PluginState::Ready)
            {
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .context("洛雪插件未完成握手与配置")?;
    host.supervisor()
        .set_network(NetworkConfig {
            allow_private: true,
            ..NetworkConfig::default()
        })
        .await?;
    Ok((host, directory))
}

fn track(mode: &str) -> Track {
    Track {
        id: Some("tr-wy-186016".into()),
        platform: "wy".into(),
        key: "186016".into(),
        name: "端到端曲目".into(),
        artists: vec![TrackArtist {
            name: "测试歌手".into(),
            id: None,
        }],
        album: None,
        duration_ms: 0,
        cover: None,
        qualities: vec![],
        extra: Some(json!({"source":"wy","songmid":"186016","mode":mode})),
    }
}

fn payload(script: &str) -> LoadInstanceRequest {
    LoadInstanceRequest {
        payload_b64: Some(STANDARD.encode(script)),
        fields: Default::default(),
    }
}

struct Http {
    base: String,
    task: JoinHandle<()>,
}
impl Drop for Http {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn http(app: Router) -> Result<Http> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Ok(Http { base, task })
}

#[tokio::test]
async fn 真实宿主握手装载dummy脚本并经宿主客户端取链() -> Result<()> {
    let upstream = http(Router::new().route("/", get(|| async { "离线响应" }))).await?;
    let (host, _directory) = host().await?;
    let source = host.supervisor().source("lx")?;
    // 保留 Go 版 dummy-source.js 的正文，仅把其中唯一出站地址改成本地测试服务。
    let script = include_str!("scripts/dummy-source.js")
        .replace("https://example.com/", &format!("{}/", upstream.base));
    let loaded = source.load("dummy", &payload(&script)).await?;
    assert_eq!(loaded.meta.name.as_deref(), Some("测试音源"));
    assert_eq!(loaded.capabilities.len(), 2);
    let link = source
        .music_url(
            "dummy",
            &MusicUrlRequest {
                track: track("normal"),
                quality: Quality::K320,
            },
        )
        .await?;
    assert_eq!(
        link.url,
        "https://cdn.example.com/wy/186016.320k.mp3?ok=200"
    );
    assert_eq!(link.quality, None);
    source.unload("dummy").await?;
    source.unload("dummy").await?;
    ensure!(
        matches!(source.music_url("dummy",&MusicUrlRequest { track:track("normal"),quality:Quality::K320 }).await,Err(CallError::Remote { error,.. }) if error.code == ErrorCode::InstanceNotLoaded)
    );
    host.shutdown().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 真实断连卸载和重复装载都取消对应js资源() -> Result<()> {
    let (started, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let upstream = http(Router::new().route(
        "/slow",
        get(move || {
            let started = started.clone();
            async move {
                let _ = started.send(());
                sleep(Duration::from_millis(150)).await;
                "迟到响应"
            }
        }),
    ))
    .await?;
    let (host, _directory) = host().await?;
    let source = host.supervisor().source("lx")?;
    let script = format!(
        r#"
        let late = 0;
        lx.on('request', ({{action, info}}) => {{
            if (action === 'pic') return 'https://image.example.test/' + late;
            if (action === 'lyric') return {{lyric:'[00:00.00]' + late}};
            if (info.musicInfo.mode === 'fetch') return new Promise(resolve => __host.fetch({{url:{url:?}}}, () => {{ late++; resolve('https://audio.example.test/late'); }}));
            if (info.musicInfo.mode === 'never') return new Promise(() => {{}});
            return 'https://audio.example.test/normal';
        }});
        lx.send('inited', {{sources:{{wy:{{actions:['musicUrl','lyric','pic'],qualitys:['320k']}}}}}});
    "#,
        url = format!("{}/slow", upstream.base)
    );
    source.load("active", &payload(&script)).await?;
    let cancelled = tokio::spawn({
        let source = source.clone();
        async move {
            source
                .music_url(
                    "active",
                    &MusicUrlRequest {
                        track: track("fetch"),
                        quality: Quality::K320,
                    },
                )
                .await
        }
    });
    timeout(Duration::from_secs(2), requests.recv())
        .await
        .context("脚本没有发起 HTTP")?
        .context("服务已结束")?;
    cancelled.abort();
    let _ = cancelled.await;
    sleep(Duration::from_millis(250)).await;
    assert_eq!(
        source
            .pic(
                "active",
                &TrackMediaRequest {
                    track: track("normal")
                }
            )
            .await?
            .url,
        "https://image.example.test/0"
    );
    assert_eq!(
        source
            .lyric(
                "active",
                &TrackMediaRequest {
                    track: track("normal")
                }
            )
            .await?
            .lyric,
        "[00:00.00]0"
    );

    let unloaded = tokio::spawn({
        let source = source.clone();
        async move {
            source
                .music_url(
                    "active",
                    &MusicUrlRequest {
                        track: track("never"),
                        quality: Quality::K320,
                    },
                )
                .await
        }
    });
    sleep(Duration::from_millis(30)).await;
    source.unload("active").await?;
    ensure!(
        matches!(unloaded.await?,Err(CallError::Remote { error,.. }) if error.code == ErrorCode::InstanceNotLoaded)
    );

    source.load("replace", &payload(&script)).await?;
    let old = tokio::spawn({
        let source = source.clone();
        async move {
            source
                .music_url(
                    "replace",
                    &MusicUrlRequest {
                        track: track("never"),
                        quality: Quality::K320,
                    },
                )
                .await
        }
    });
    sleep(Duration::from_millis(30)).await;
    let replacement = "lx.on('request',()=> 'https://audio.example.test/replacement'); lx.send('inited',{sources:{wy:['320k']}});";
    source.load("replace", &payload(replacement)).await?;
    ensure!(
        matches!(old.await?,Err(CallError::Remote { error,.. }) if error.code == ErrorCode::InstanceNotLoaded)
    );
    assert_eq!(
        source
            .music_url(
                "replace",
                &MusicUrlRequest {
                    track: track("normal"),
                    quality: Quality::K320
                }
            )
            .await?
            .url,
        "https://audio.example.test/replacement"
    );

    let slow_init = format!(
        "__host.fetch({{url:{:?}}},() => setTimeout(() => lx.send('inited',{{sources:{{wy:['320k']}}}}),300));",
        format!("{}/slow", upstream.base)
    );
    let partial = tokio::spawn({
        let source = source.clone();
        async move { source.load("partial", &payload(&slow_init)).await }
    });
    timeout(Duration::from_secs(2), requests.recv())
        .await?
        .context("初始化未请求本地服务")?;
    partial.abort();
    let _ = partial.await;
    sleep(Duration::from_millis(500)).await;
    ensure!(
        matches!(source.music_url("partial",&MusicUrlRequest { track:track("normal"),quality:Quality::K320 }).await,Err(CallError::Remote { error,.. }) if error.code == ErrorCode::InstanceNotLoaded)
    );
    source.load("partial", &payload(replacement)).await?;
    assert_eq!(
        source
            .music_url(
                "partial",
                &MusicUrlRequest {
                    track: track("normal"),
                    quality: Quality::K320
                }
            )
            .await?
            .url,
        "https://audio.example.test/replacement"
    );
    host.shutdown().await
}
