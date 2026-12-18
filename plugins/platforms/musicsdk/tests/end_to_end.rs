#![cfg(target_os = "linux")]
//! 从安装目录启动真实宿主和真实插件进程；原生酷我 HTTP 经本地 SOCKS5h 隧道，不访问公网。

use anyhow::{Context as _, Result, ensure};
use axum::{
    Router,
    body::Body,
    extract::{Query, State},
    http::{Response, StatusCode, Uri},
    response::IntoResponse as _,
    routing::get,
};
use lxsc_host::{
    Host,
    config::Config,
    plugins::{client::CallError, supervisor::PluginState},
};
use lxsc_plugin_sdk::proto::{
    Empty, ErrorCode, ErrorResponse, Manifest, NetworkConfig, Track, TrackArtist,
    TrackMediaRequest, header, path,
    platform::{SearchRequest, TrackRequest},
};
use serde_json::json;
use std::{
    collections::HashMap,
    env, fs,
    os::unix::fs::PermissionsExt as _,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    task::{JoinHandle, JoinSet},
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
    let plugin = directory.join("plugins/platforms/musicsdk");
    let entry = plugin.join(&manifest.entry[target]);
    fs::create_dir_all(entry.parent().context("入口没有父目录")?)?;
    // 默认测试 cargo 产物，也可显式安装已核验的静态 release，复用同一套宿主测试。
    let binary = env::var_os("LXSC_MUSICSDK_E2E_BIN")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_lxsc-plugin-musicsdk").into());
    fs::copy(binary, &entry)?;
    fs::set_permissions(&entry, fs::Permissions::from_mode(0o755))?;
    fs::write(plugin.join("plugin.json"), serde_json::to_vec(&manifest)?)?;
    Ok(())
}
async fn host() -> Result<(Host, tempfile::TempDir)> {
    let directory = tempfile::Builder::new()
        .prefix("sdk-e2e-")
        .tempdir_in("/tmp")?;
    stage(directory.path())?;
    let host = Host::start(Config {
        listen: "127.0.0.1:0".into(),
        data_dir: directory.path().into(),
        admin_password: "fixture-musicsdk-password".into(),
        ..Config::default()
    })
    .await?;
    timeout(Duration::from_secs(15), async {
        loop {
            if host
                .supervisor()
                .status("musicsdk")
                .is_some_and(|status| status.state == PluginState::Ready)
            {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .context("五平台插件未完成握手与配置")?;
    Ok((host, directory))
}
fn raw_client(host: &Host, directory: &Path) -> Result<reqwest::Client> {
    // 宿主没有公开底层连接 API；只读取本测试刚启动的子进程随机令牌，不写文件也不输出。
    let pid = host
        .supervisor()
        .status("musicsdk")
        .and_then(|status| status.pid)
        .context("没有测试插件 PID")?;
    let environment = fs::read(format!("/proc/{pid}/environ"))?;
    let token = environment
        .split(|byte| *byte == 0)
        .find_map(|entry| entry.strip_prefix(b"LXSC_PLUGIN_TOKEN="))
        .context("没有测试插件令牌")?;
    let token = std::str::from_utf8(token)?;
    let mut authorization = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))?;
    authorization.set_sensitive(true);
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(reqwest::header::AUTHORIZATION, authorization);
    Ok(reqwest::Client::builder()
        .unix_socket(directory.join("run/musicsdk.sock"))
        .default_headers(headers)
        .no_proxy()
        .pool_max_idle_per_host(0)
        .http1_only()
        .timeout(Duration::from_secs(3))
        .build()?)
}

#[derive(Clone)]
struct UpstreamState {
    label: &'static str,
    count: Arc<AtomicUsize>,
    cancelled: Arc<AtomicUsize>,
    started: mpsc::UnboundedSender<()>,
}
struct CancelGuard {
    counter: Arc<AtomicUsize>,
    completed: bool,
}
impl Drop for CancelGuard {
    fn drop(&mut self) {
        if !self.completed {
            self.counter.fetch_add(1, Ordering::SeqCst);
        }
    }
}
async fn upstream(
    State(state): State<UpstreamState>,
    uri: Uri,
    Query(query): Query<HashMap<String, String>>,
) -> Response<Body> {
    state.count.fetch_add(1, Ordering::SeqCst);
    let mut guard = CancelGuard {
        counter: state.cancelled,
        completed: false,
    };
    let key = query.get("mid").map(String::as_str).unwrap_or("123");
    if key.starts_with("slow") {
        let _ = state.started.send(());
        sleep(Duration::from_secs(5)).await;
    }
    let response = if uri.path() == "/lyric" {
        "[00:01.00]本地歌词\n[00:02.00]下一行".into_response()
    } else if key == "rate" {
        (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "2")], "{}").into_response()
    } else if key == "missing" {
        (StatusCode::NOT_FOUND, "{}").into_response()
    } else if key == "bad" {
        "{}".into_response()
    } else {
        axum::Json(json!({"code":200,"data":{"name":format!("{}曲目",state.label),"artist":"测试歌手","album":"测试专辑","albumid":77,"pic":"https://image.example.test/77","songTimeMinutes":"03:21","hasLossless":true,"ignored":if key=="large" {"a".repeat(2048)} else {String::new()}}})).into_response()
    };
    guard.completed = true;
    response
}
struct LocalProxy {
    proxy: String,
    base: String,
    state: UpstreamState,
    starts: mpsc::UnboundedReceiver<()>,
    http_task: JoinHandle<()>,
    proxy_task: JoinHandle<()>,
}
impl Drop for LocalProxy {
    fn drop(&mut self) {
        self.http_task.abort();
        self.proxy_task.abort();
    }
}
async fn socks(mut client: TcpStream, address: std::net::SocketAddr) -> Result<()> {
    let mut greeting = [0_u8; 2];
    client.read_exact(&mut greeting).await?;
    ensure!(greeting[0] == 5, "不是 SOCKS5 请求");
    let mut methods = vec![0; usize::from(greeting[1])];
    client.read_exact(&mut methods).await?;
    ensure!(methods.contains(&0), "测试代理仅支持无认证");
    client.write_all(&[5, 0]).await?;
    let mut request = [0_u8; 4];
    client.read_exact(&mut request).await?;
    ensure!(request[..3] == [5, 1, 0], "不是 SOCKS5 CONNECT");
    let length = match request[3] {
        1 => 4,
        3 => usize::from(client.read_u8().await?),
        4 => 16,
        _ => anyhow::bail!("SOCKS 地址类型无效"),
    };
    let mut target = vec![0; length + 2];
    client.read_exact(&mut target).await?;
    // 本地代理从不连接请求中的域名，所有目标只连本测试的本地 HTTP 服务。
    let mut server = TcpStream::connect(address).await?;
    client.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0]).await?;
    tokio::io::copy_bidirectional(&mut client, &mut server).await?;
    Ok(())
}
impl LocalProxy {
    async fn new(label: &'static str) -> Result<Self> {
        let http = TcpListener::bind("127.0.0.1:0").await?;
        let address = http.local_addr()?;
        let base = format!("http://{address}");
        let (started, starts) = mpsc::unbounded_channel();
        let state = UpstreamState {
            label,
            count: Arc::default(),
            cancelled: Arc::default(),
            started,
        };
        let app = Router::new()
            .fallback(get(upstream))
            .with_state(state.clone());
        let http_task = tokio::spawn(async move {
            axum::serve(http, app).await.unwrap();
        });
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let proxy = format!("socks5h://{}", listener.local_addr()?);
        let proxy_task = tokio::spawn(async move {
            let mut tasks = JoinSet::new();
            loop {
                tokio::select! {
                    accepted=listener.accept()=> { let Ok((client,_))=accepted else {break;}; tasks.spawn(socks(client,address)); }
                    Some(_)=tasks.join_next()=> {}
                }
            }
        });
        Ok(Self {
            proxy,
            base,
            state,
            starts,
            http_task,
            proxy_task,
        })
    }
    fn network(&self) -> NetworkConfig {
        NetworkConfig {
            proxy: Some(self.proxy.clone()),
            allow_private: true,
            max_concurrent: 64,
            timeout_ms: 5000,
            ..NetworkConfig::default()
        }
    }
    fn count(&self) -> usize {
        self.state.count.load(Ordering::SeqCst)
    }
    async fn started(&mut self) -> Result<()> {
        timeout(Duration::from_secs(3), self.starts.recv())
            .await?
            .context("请求没有进入本地上游")
    }
    async fn cancelled(&self, before: usize) -> Result<()> {
        timeout(Duration::from_secs(3), async {
            while self.state.cancelled.load(Ordering::SeqCst) <= before {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .context("插件取消没有关闭实际 HTTP 隧道")
    }
}
fn media_track(url: String) -> Track {
    Track {
        id: None,
        platform: "mg".into(),
        key: "123".into(),
        name: "测试曲目".into(),
        artists: vec![TrackArtist {
            name: "测试歌手".into(),
            id: None,
        }],
        album: None,
        duration_ms: 0,
        cover: None,
        qualities: vec![],
        extra: Some(
            json!({"source":"mg","songmid":"123","copyrightId":"COPYRIGHT123","lrcUrl":url,"mrcUrl":null}),
        ),
    }
}
fn remote(error: CallError, expected: ErrorCode) -> Result<()> {
    ensure!(
        matches!(error,CallError::Remote {error,..} if error.code==expected),
        "不是预期的远端协议错误"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 真实安装布局握手ready五平台能力与协议返回() -> Result<()> {
    let proxy = LocalProxy::new("代理甲").await?;
    let (host, directory) = host().await?;
    ensure!(
        directory
            .path()
            .join("plugins/platforms/musicsdk/plugin.json")
            .is_file(),
        "清单布局错误"
    );
    host.supervisor().set_network(proxy.network()).await?;
    for platform in ["wy", "tx", "kw", "kg", "mg"] {
        ensure!(
            !host
                .supervisor()
                .platform(platform)?
                .boards(&Empty {})
                .await?
                .items
                .is_empty(),
            "平台没有榜单"
        );
    }
    let kw = host.supervisor().platform("kw")?;
    let track = kw.track(&TrackRequest { key: "123".into() }).await?;
    track.validate_platform_result()?;
    ensure!(track.id.is_none(), "平台填了宿主 ID");
    ensure!(
        track.name == "代理甲曲目" && track.duration_ms == 201000,
        "单曲归一化不正确"
    );
    ensure!(
        track
            .extra
            .as_ref()
            .is_some_and(|extra| extra["songmid"] == "123"),
        "没有扁平 musicInfo"
    );
    let query = SearchRequest {
        query: "离线".into(),
        page: 1,
        limit: 2,
    };
    ensure!(
        matches!(kw.search_artists(&query).await, Err(CallError::Unsupported)),
        "宿主未按清单拒绝未声明能力"
    );
    let client = raw_client(&host, directory.path())?;
    let response = client
        .post("http://socket.invalid/v1/platform/kw/search/artists")
        .json(&query)
        .send()
        .await?;
    let error: ErrorResponse = response.json().await?;
    ensure!(
        error.error.code == ErrorCode::Unsupported,
        "插件未返回 unsupported"
    );
    let error = kw
        .track(&TrackRequest { key: "rate".into() })
        .await
        .unwrap_err();
    ensure!(
        matches!(error,CallError::Remote {error,..} if error.code==ErrorCode::RateLimited && error.retry_after_ms==Some(2000)),
        "限流响应不正确"
    );
    remote(
        kw.track(&TrackRequest {
            key: "missing".into(),
        })
        .await
        .unwrap_err(),
        ErrorCode::NotFound,
    )?;
    remote(
        kw.track(&TrackRequest { key: "bad".into() })
            .await
            .unwrap_err(),
        ErrorCode::Upstream,
    )?;
    ensure!(proxy.count() == 4, "SDK 对业务错误做了重试");
    host.shutdown().await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 常驻环境每次http采用最新代理超时体积与私网配置() -> Result<()> {
    let proxy_a = LocalProxy::new("代理甲").await?;
    let proxy_b = LocalProxy::new("代理乙").await?;
    let (host, _directory) = host().await?;
    let kw = host.supervisor().platform("kw")?;
    host.supervisor().set_network(proxy_a.network()).await?;
    ensure!(
        kw.track(&TrackRequest { key: "123".into() }).await?.name == "代理甲曲目",
        "没有使用初始代理"
    );
    host.supervisor().set_network(proxy_b.network()).await?;
    ensure!(
        kw.track(&TrackRequest { key: "123".into() }).await?.name == "代理乙曲目",
        "常驻环境保存了旧客户端"
    );
    ensure!(
        proxy_a.count() == 1 && proxy_b.count() == 1,
        "代理更新未生效"
    );
    let mut network = proxy_b.network();
    network.timeout_ms = 40;
    host.supervisor().set_network(network).await?;
    remote(
        kw.track(&TrackRequest { key: "slow".into() })
            .await
            .unwrap_err(),
        ErrorCode::Timeout,
    )?;
    proxy_b.cancelled(0).await?;
    let mut network = proxy_b.network();
    network.max_body_bytes = 1024;
    host.supervisor().set_network(network).await?;
    remote(
        kw.track(&TrackRequest {
            key: "large".into(),
        })
        .await
        .unwrap_err(),
        ErrorCode::Upstream,
    )?;
    let mut network = proxy_b.network();
    network.allow_private = false;
    host.supervisor().set_network(network).await?;
    let mg = host.supervisor().platform("mg")?;
    let track = media_track(format!("{}/lyric", proxy_b.base));
    let before = proxy_b.count();
    remote(
        mg.lyric(&TrackMediaRequest {
            track: track.clone(),
        })
        .await
        .unwrap_err(),
        ErrorCode::Upstream,
    )?;
    ensure!(proxy_b.count() == before, "私网禁令未生效");
    host.supervisor().set_network(proxy_b.network()).await?;
    ensure!(
        mg.lyric(&TrackMediaRequest { track })
            .await?
            .lyric
            .contains("本地歌词"),
        "允许私网的热配置未生效"
    );
    host.shutdown().await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 宿主客户端断连与更短deadline都中止实际上游() -> Result<()> {
    let mut proxy = LocalProxy::new("代理甲").await?;
    let (host, directory) = host().await?;
    host.supervisor().set_network(proxy.network()).await?;
    let kw = host.supervisor().platform("kw")?;
    kw.track(&TrackRequest { key: "123".into() }).await?;
    let client = kw.clone();
    let task =
        tokio::spawn(async move { client.track(&TrackRequest { key: "slow".into() }).await });
    proxy.started().await?;
    task.abort();
    let _ = task.await;
    proxy.cancelled(0).await?;
    let client = raw_client(&host, directory.path())?;
    let before = proxy.state.cancelled.load(Ordering::SeqCst);
    let response = client
        .post(format!(
            "http://socket.invalid{}",
            path::platform::TRACK.replace("{platform}", "kw")
        ))
        .header(header::DEADLINE_MS, "80")
        .json(&TrackRequest { key: "slow".into() })
        .send()
        .await?;
    let status = response.status();
    let error: ErrorResponse = response.json().await?;
    ensure!(
        status == StatusCode::GATEWAY_TIMEOUT && error.error.code == ErrorCode::Timeout,
        "SDK 未应用较短 deadline"
    );
    proxy.cancelled(before).await?;
    ensure!(
        host.supervisor()
            .status("musicsdk")
            .is_some_and(|status| status.state == PluginState::Ready),
        "取消后插件不再 Ready"
    );
    ensure!(
        kw.track(&TrackRequest { key: "123".into() }).await?.name == "代理甲曲目",
        "取消污染了常驻环境"
    );
    host.shutdown().await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 实际插件运行与排队满额返回busy并释放取消额度() -> Result<()> {
    let mut proxy = LocalProxy::new("代理甲").await?;
    let (host, _directory) = host().await?;
    host.supervisor().set_network(proxy.network()).await?;
    let kw = host.supervisor().platform("kw")?;
    kw.track(&TrackRequest { key: "123".into() }).await?;
    let mut tasks = JoinSet::new();
    for key in 0..43 {
        let client = kw.clone();
        tasks.spawn(async move {
            client
                .track(&TrackRequest {
                    key: format!("slow{key}"),
                })
                .await
        });
    }
    let busy = timeout(Duration::from_secs(3), tasks.join_next())
        .await?
        .context("没有满额结果")??;
    remote(busy.unwrap_err(), ErrorCode::Busy)?;
    // 闸已满不代表 HTTP 已进入上游；先见到实际慢请求，才能断言其连接被取消。
    proxy.started().await?;
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    proxy.cancelled(0).await?;
    ensure!(
        kw.track(&TrackRequest { key: "123".into() }).await?.name == "代理甲曲目",
        "排队取消未释放执行额度"
    );
    host.shutdown().await
}
