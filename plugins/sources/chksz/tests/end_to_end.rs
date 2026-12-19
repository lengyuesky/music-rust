#![cfg(target_os = "linux")]

use std::{
    env, fs,
    os::unix::fs::PermissionsExt as _,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context as _, Result, ensure};
use axum::{
    Router,
    body::Body,
    extract::State,
    http::{Response, StatusCode, Uri},
};
use lxsc_host::{
    Host,
    config::Config,
    plugins::{
        client::{CallError, SourceClient},
        supervisor::PluginState,
    },
};
use lxsc_plugin_chksz::ChkszPlugin;
use lxsc_plugin_sdk::run_source;
use lxsc_proto::{
    ErrorCode, LINUX_AMD64, LINUX_ARM64, Manifest, NetworkConfig, Quality, Track, TrackArtist,
    source::{LoadInstanceRequest, MusicUrlRequest, SourceAction},
};
use reqwest::Url;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    net::TcpListener,
    task::JoinHandle,
    time::{sleep, timeout},
};

const TEST_BASE: &str = "LXSC_CHKSZ_TEST_BASE";
const WAIT: Duration = Duration::from_secs(15);

/// 宿主以无参数入口启动本测试的辅助进程，正式二进制不含基址覆盖开关。
#[tokio::test]
async fn 插件测试辅助进程() -> Result<()> {
    if let Ok(base) = env::var(TEST_BASE) {
        run_source(env!("CARGO_PKG_VERSION"), ChkszPlugin::with_base_url(base)).await?;
    }
    Ok(())
}

fn data_dir() -> Result<TempDir> {
    // 保证宿主与插件的 Unix 套接字路径不会超出内核长度上限。
    Ok(tempfile::Builder::new()
        .prefix("chksz-")
        .tempdir_in("/tmp")?)
}

fn target() -> &'static str {
    match env::consts::ARCH {
        "x86_64" => LINUX_AMD64,
        "aarch64" => LINUX_ARM64,
        other => panic!("测试没有架构 {other} 的插件入口"),
    }
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn stage(dir: &Path, test_base: Option<&str>) -> Result<()> {
    let manifest: Manifest = serde_json::from_str(include_str!("../plugin.json"))?;
    manifest.validate()?;
    let folder = dir.join("plugins/sources/chksz");
    let entry = folder.join(&manifest.entry[target()]);
    fs::create_dir_all(entry.parent().context("插件入口缺少父目录")?)?;
    match test_base {
        Some(base) => {
            let test = env::current_exe()?;
            let test = test.to_str().context("测试程序路径不是 UTF-8")?;
            // 仅临时测试包设置此变量；通过真实 SDK 监听套接字并响应宿主握手。
            let logs = dir.join("chksz-stderr.log");
            let logs = logs.to_str().context("测试日志路径不是 UTF-8")?;
            fs::write(
                &entry,
                format!(
                    "#!/bin/sh\nexport {TEST_BASE}={}\nexec {} --exact 插件测试辅助进程 --nocapture 2>{}\n",
                    shell_quote(base),
                    shell_quote(test),
                    shell_quote(logs),
                ),
            )?;
        }
        None => {
            fs::copy(env!("CARGO_BIN_EXE_lxsc-plugin-chksz"), &entry)?;
        }
    }
    fs::set_permissions(&entry, fs::Permissions::from_mode(0o755))?;
    fs::write(folder.join("plugin.json"), serde_json::to_vec(&manifest)?)?;
    Ok(())
}

async fn start_host(dir: &Path) -> Result<Host> {
    Host::start(Config {
        listen: "127.0.0.1:0".into(),
        data_dir: dir.into(),
        admin_password: "仅供本地集成测试使用的口令".into(),
        ..Config::default()
    })
    .await
}

async fn source(host: &Host) -> Result<SourceClient> {
    timeout(WAIT, async {
        loop {
            if host
                .supervisor()
                .status("chksz")
                .is_some_and(|status| status.state == PluginState::Ready)
            {
                return host.supervisor().source("chksz");
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .context("等待 ChKSz 握手与配置完成超时")?
}

fn load(key: Value) -> LoadInstanceRequest {
    LoadInstanceRequest {
        payload_b64: None,
        fields: [("apiKey".into(), key)].into_iter().collect(),
    }
}

fn request(platform: &str, key: &str) -> MusicUrlRequest {
    MusicUrlRequest {
        track: Track {
            id: Some(format!("tr-{platform}-{key}")),
            platform: platform.into(),
            key: key.into(),
            name: "端到端测试曲目".into(),
            artists: vec![TrackArtist {
                name: "测试歌手".into(),
                id: None,
            }],
            album: None,
            duration_ms: 0,
            cover: None,
            qualities: vec![],
            extra: Some(json!({"songmid": "wrong-mid", "songId": 999, "hash": "wrong-hash"})),
        },
        quality: Quality::K320,
    }
}

fn remote(error: CallError, code: ErrorCode) -> lxsc_proto::PluginError {
    match error {
        CallError::Remote { status, error } => {
            assert_eq!(status.as_u16(), code.http_status());
            assert_eq!(error.code, code);
            assert!(!error.message.contains("auth-key"));
            assert!(!error.message.contains("limited-key"));
            assert!(!error.message.contains("leak-key"));
            assert!(!error.message.contains("apikey"));
            assert!(!error.message.contains("http://"));
            assert!(!error.message.contains("https://"));
            error
        }
        other => panic!("应收到协议错误，实际收到 {other}"),
    }
}

struct Upstream {
    base_url: String,
    seen: Arc<Mutex<Vec<Uri>>>,
    task: JoinHandle<()>,
}

impl Upstream {
    async fn start() -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base_url = format!("http://{}", listener.local_addr()?);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new()
            .fallback(upstream_reply)
            .with_state(seen.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Ok(Self {
            base_url,
            seen,
            task,
        })
    }

    fn calls(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

impl Drop for Upstream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn upstream_reply(
    State(seen): State<Arc<Mutex<Vec<Uri>>>>,
    request: axum::http::Request<Body>,
) -> Response<Body> {
    assert_eq!(request.method(), "GET");
    assert_eq!(request.headers()["accept"], "application/json");
    seen.lock().unwrap().push(request.uri().clone());
    let url = Url::parse(&format!("http://fixture.invalid{}", request.uri())).unwrap();
    let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(query["type"], "json");
    let mut response = Response::builder().header("content-type", "application/json");
    let body = match query["apikey"].as_str() {
        "auth-key" => {
            response = response.status(StatusCode::UNAUTHORIZED);
            json!({"code": 401, "msg": "密钥 auth-key 无效"})
        }
        "limited-key" => {
            response = response.header("retry-after", "30");
            json!({"code": "429", "msg": "limited-key 受限"})
        }
        "leak-key" => json!({"code": 200, "url": "https://audio.invalid/play?apikey=leak-key"}),
        _ => match url.path() {
            "/api/163_music" => {
                let level = match query["id"].as_str() {
                    "higher" => "higher",
                    "sky" => "sky",
                    "jyeffect" => "jyeffect",
                    "jymaster" => "jymaster",
                    _ => "lossless",
                };
                json!({"code": 200, "data": {"url": "https://audio.invalid/wy.flac", "level": level}})
            }
            "/api/qq_music" => match query["mid"].as_str() {
                "numeric-bitrate" => {
                    json!({"code":200,"url":"https://audio.invalid/tx.flac","bitrate":320})
                }
                "extra-data" => {
                    json!({"url":"https://audio.invalid/tx.flac","bitrate":"320","level":1,"data":[]})
                }
                "data-fallback" => {
                    json!({"data":{"url":"https://audio.invalid/tx.flac","bitrate":128}})
                }
                _ => {
                    json!({"code": "200", "url": "https://audio.invalid/tx.flac", "bitrate": "hires"})
                }
            },
            "/api/kugou_music" => {
                json!({"code": 200, "url": "https://audio.invalid/kg.mp3", "bitrate": "320k"})
            }
            other => panic!("意外的 ChKSz 接口路径 {other}"),
        },
    };
    response.body(Body::from(body.to_string())).unwrap()
}

#[tokio::test]
async fn 真实宿主握手装载取链并验证受限出站与实例生命周期() -> Result<()> {
    let upstream = Upstream::start().await?;
    let dir = data_dir()?;
    stage(dir.path(), Some(&upstream.base_url))?;
    let host = start_host(dir.path()).await?;
    let result: Result<()> = async {
        let source = source(&host).await?;
        assert_eq!(host.supervisor().list().len(), 1);
        let missing = LoadInstanceRequest {
            payload_b64: None,
            fields: Default::default(),
        };
        remote(
            source.load("missing", &missing).await.unwrap_err(),
            ErrorCode::LoadFailed,
        );
        for invalid in [
            json!(null),
            json!(123),
            json!(""),
            json!("中文"),
            json!("has space"),
            json!("k".repeat(257)),
        ] {
            remote(
                source.load("invalid", &load(invalid)).await.unwrap_err(),
                ErrorCode::LoadFailed,
            );
        }
        remote(
            source
                .music_url("invalid", &request("wy", "123"))
                .await
                .unwrap_err(),
            ErrorCode::InstanceNotLoaded,
        );
        let mut payload = load(json!("valid-key"));
        payload.payload_b64 = Some("eA==".into());
        remote(
            source.load("payload", &payload).await.unwrap_err(),
            ErrorCode::LoadFailed,
        );

        let loaded = source.load("main", &load(json!("  valid-key  "))).await?;
        loaded.validate()?;
        assert_eq!(loaded.meta.name.as_deref(), Some("ChKSz API"));
        assert_eq!(loaded.capabilities.len(), 3);
        for (capability, platform) in loaded.capabilities.iter().zip(["wy", "tx", "kg"]) {
            assert_eq!(capability.platform, platform);
            assert_eq!(capability.actions, [SourceAction::MusicUrl]);
            assert_eq!(
                capability.qualities,
                [
                    Quality::K128,
                    Quality::K320,
                    Quality::Flac,
                    Quality::Flac24bit,
                    Quality::Master
                ]
            );
        }
        // 默认禁止私网，确认 PluginHttp 未绕过宿主下发的限制。
        let error = remote(
            source
                .music_url("main", &request("wy", "1315196858"))
                .await
                .unwrap_err(),
            ErrorCode::Upstream,
        );
        // 细分原因需穿过插件进程边界到达宿主，测试诊断才能提示 fake-ip 等私网解析。
        assert_eq!(error.reason.as_deref(), Some("private_address"));
        assert_eq!(upstream.calls(), 0);
        host.supervisor()
            .set_network(NetworkConfig {
                allow_private: true,
                timeout_ms: 3_000,
                ..NetworkConfig::default()
            })
            .await?;

        for (platform, key, path, id_parameter, expected_id, url, actual) in [
            (
                "wy",
                "1315196858",
                "/api/163_music",
                "id",
                "1315196858",
                "https://audio.invalid/wy.flac",
                None,
            ),
            (
                "tx",
                "0039MnYb0qxYhV",
                "/api/qq_music",
                "mid",
                "0039MnYb0qxYhV",
                "https://audio.invalid/tx.flac",
                None,
            ),
            (
                "kg",
                "48c685f679ffc7cf08b8a8341ca9db44",
                "/api/kugou_music",
                "id",
                "48C685F679FFC7CF08B8A8341CA9DB44",
                "https://audio.invalid/kg.mp3",
                None,
            ),
        ] {
            let resolved = source.music_url("main", &request(platform, key)).await?;
            assert_eq!(resolved.url, url);
            assert_eq!(resolved.quality, actual);
            let seen = upstream.seen.lock().unwrap();
            let url = Url::parse(&format!("http://fixture.invalid{}", seen.last().unwrap()))?;
            let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
            assert_eq!(url.path(), path);
            assert_eq!(query[id_parameter], expected_id);
            assert_eq!(query["apikey"], "valid-key");
            assert_eq!(
                query[if platform == "wy" { "level" } else { "size" }],
                if platform == "wy" { "exhigh" } else { "320k" }
            );
        }
        assert_eq!(upstream.calls(), 3);
        // 重复装载失败不能抹掉已工作的实例。
        remote(
            source.load("main", &load(json!(""))).await.unwrap_err(),
            ErrorCode::LoadFailed,
        );
        source.music_url("main", &request("tx", "123")).await?;
        assert_eq!(upstream.calls(), 4);

        for (platform, key, actual) in [
            ("wy", "higher", Some(Quality::K192)),
            ("wy", "sky", None),
            ("wy", "jyeffect", None),
            ("wy", "jymaster", None),
            ("tx", "numeric-bitrate", None),
            ("tx", "extra-data", None),
            ("tx", "data-fallback", Some(Quality::K128)),
        ] {
            let resolved = source.music_url("main", &request(platform, key)).await?;
            assert_eq!(resolved.quality, actual);
            assert!(resolved.quality.unwrap_or(Quality::K320).rank() <= Quality::K320.rank());
        }

        source.load("auth", &load(json!("auth-key"))).await?;
        remote(
            source
                .music_url("auth", &request("wy", "123"))
                .await
                .unwrap_err(),
            ErrorCode::Auth,
        );
        let before = upstream.calls();
        remote(
            source
                .music_url("auth", &request("tx", "456"))
                .await
                .unwrap_err(),
            ErrorCode::Auth,
        );
        assert_eq!(upstream.calls(), before, "认证暂停期间不能调用上游");
        source.load("auth", &load(json!("  auth-key  "))).await?;
        remote(
            source
                .music_url("auth", &request("tx", "456"))
                .await
                .unwrap_err(),
            ErrorCode::Auth,
        );
        assert_eq!(upstream.calls(), before, "相同密钥重复装载不能清除暂停");
        source.music_url("main", &request("tx", "123")).await?;
        source.load("auth", &load(json!("replacement-key"))).await?;
        source.music_url("auth", &request("wy", "123")).await?;

        source.load("limited", &load(json!("limited-key"))).await?;
        let error = remote(
            source
                .music_url("limited", &request("tx", "123"))
                .await
                .unwrap_err(),
            ErrorCode::RateLimited,
        );
        assert_eq!(error.retry_after_ms, Some(30_000));
        let before = upstream.calls();
        let error = remote(
            source
                .music_url("limited", &request("tx", "456"))
                .await
                .unwrap_err(),
            ErrorCode::RateLimited,
        );
        ensure!(
            error
                .retry_after_ms
                .is_some_and(|wait| wait > 0 && wait <= 30_000),
            "限流错误缺少剩余等待时间"
        );
        assert_eq!(upstream.calls(), before);
        source.load("leak", &load(json!("leak-key"))).await?;
        remote(
            source
                .music_url("leak", &request("tx", "123"))
                .await
                .unwrap_err(),
            ErrorCode::InvalidResponse,
        );
        source.unload("main").await?;
        source.unload("main").await?;
        remote(
            source
                .music_url("main", &request("tx", "123"))
                .await
                .unwrap_err(),
            ErrorCode::InstanceNotLoaded,
        );
        let logs = fs::read_to_string(dir.path().join("chksz-stderr.log"))?;
        let mut messages = Vec::new();
        for line in logs.lines().filter(|line| !line.is_empty()) {
            let log: Value = serde_json::from_str(line).context("插件日志必须为合法 JSON")?;
            assert_eq!(log["level"], "warn");
            let message = log["msg"].as_str().context("告警须含字符串消息")?;
            assert!(message.starts_with("ChKSz 取链失败 platform="));
            messages.push(message.to_owned());
        }
        for category in [
            "private_address",
            "http_status=401",
            "biz_code=429",
            "key_leak",
        ] {
            assert!(messages.iter().any(|message| message.ends_with(category)));
        }
        for secret in [
            "auth-key",
            "limited-key",
            "leak-key",
            "valid-key",
            "replacement-key",
            "apikey",
            "http://",
            "https://",
            "audio.invalid",
            "无效",
            "受限",
        ] {
            assert!(!logs.contains(secret), "日志不能含凭据、地址或上游正文");
        }
        Ok(())
    }
    .await;
    let stopped = host.shutdown().await;
    result?;
    stopped
}

#[tokio::test]
async fn 正式可执行文件通过真实宿主握手与装载() -> Result<()> {
    let dir = data_dir()?;
    stage(dir.path(), None)?;
    let host = start_host(dir.path()).await?;
    let result: Result<()> = async {
        let source = source(&host).await?;
        let loaded = source
            .load("production", &load(json!("fixture-only-key")))
            .await?;
        assert_eq!(loaded.capabilities.len(), 3);
        source.unload("production").await?;
        Ok(())
    }
    .await;
    let stopped = host.shutdown().await;
    result?;
    stopped
}
