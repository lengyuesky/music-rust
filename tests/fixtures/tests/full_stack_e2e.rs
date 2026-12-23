#![cfg(target_os = "linux")]

//! 五个官方插件与真实宿主的联合联调：原生平台解析器、两种服务、网页、FFmpeg 和持久统计。
//! 所有出站均经只连接本地服务器的 SOCKS5h 代理；没有公网 DNS、图床或自定义歌词依赖。
//! ChKSz 先验证正式入口与其他四插件共存，再沿用其官方端到端测试的辅助进程方法，
//! 仅通过库构造器注入离线基址，不给生产二进制添加环境开关或放宽 TLS 证书校验。

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    env, fs,
    io::Cursor,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context as _, Result, ensure};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::HeaderMap,
    response::Response,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use image::{DynamicImage, ImageFormat};
use lxsc_host::{
    Host,
    config::Config,
    db::{Db, now_ms},
    plugins::supervisor::PluginState,
};
use lxsc_plugin_chksz::ChkszPlugin;
use lxsc_proto::{LINUX_AMD64, LINUX_ARM64, Manifest};
use reqwest::{Client, Method, RequestBuilder, StatusCode, header};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
    process::Command,
    task::{JoinHandle, JoinSet},
    time::{sleep, timeout},
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{self, pki_types::PrivatePkcs8KeyDer},
};

const PASSWORD: &str = "full-stack-local-admin-password";
const API_KEY: &str = "full-stack-local-api-key";
const CHKSZ_BASE: &str = "http://chksz.offline.test";
const CHKSZ_ENV: &str = "LXSC_FULL_STACK_CHKSZ_BASE";
const PLUGINS: [&str; 5] = ["lx", "chksz", "musicsdk", "subsonic", "fnmusic"];
const PLATFORMS: [&str; 5] = ["wy", "tx", "kw", "kg", "mg"];
const SONGS: [(u32, &str); 5] = [
    (101, "离线标准曲目"),
    (102, "离线伪音频曲目"),
    (103, "离线降档曲目"),
    (104, "离线兜底曲目"),
    (105, "离线换平台曲目"),
];
const MP3_ETAG: &str = "\"full-stack-mp3-v1\"";
const FLAC_ETAG: &str = "\"full-stack-flac-v1\"";
const WAIT: Duration = Duration::from_secs(20);

/// 此测试目标也可作为独立 ChKSz 插件进程；普通 cargo test 不设置变量，立即正常结束。
#[tokio::test]
async fn 联调兜底插件辅助进程() -> Result<()> {
    if let Ok(base) = env::var(CHKSZ_ENV) {
        ensure!(base == CHKSZ_BASE, "辅助进程只能使用固定离线基址");
        ensure!(env::var("LXSC_PLUGIN_ID")? == "chksz", "辅助进程身份错误");
        lxsc_plugin_sdk::run_source(env!("CARGO_PKG_VERSION"), ChkszPlugin::with_base_url(base))
            .await?;
    }
    Ok(())
}

#[derive(Clone)]
struct Fetch {
    method: Method,
    host: String,
    path: String,
    headers: HeaderMap,
    body: Vec<u8>,
}

#[derive(Clone)]
struct UpstreamState {
    base: String,
    mp3: Arc<Vec<u8>>,
    flac: Arc<Vec<u8>>,
    requests: Arc<Mutex<Vec<Fetch>>>,
    unexpected: Arc<Mutex<Vec<String>>>,
}

struct Offline {
    state: UpstreamState,
    proxy: String,
    targets: Arc<Mutex<Vec<(String, u16)>>>,
    http_task: JoinHandle<()>,
    proxy_task: JoinHandle<()>,
}

impl Drop for Offline {
    fn drop(&mut self) {
        self.http_task.abort();
        self.proxy_task.abort();
    }
}

async fn generate_audio(format: &str) -> Result<Vec<u8>> {
    let mut command = Command::new("ffmpeg");
    command.kill_on_drop(true).args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=44100",
        "-t",
        "2",
        "-threads",
        "1",
        "-c:a",
        if format == "mp3" {
            "libmp3lame"
        } else {
            "flac"
        },
    ]);
    if format == "mp3" {
        command.args(["-b:a", "320k"]);
    }
    let generated = timeout(WAIT, command.args(["-f", format, "pipe:1"]).output())
        .await
        .context("本地音频生成超时")??;
    ensure!(
        generated.status.success() && !generated.stdout.is_empty(),
        "真实 FFmpeg 无法生成 {format}：{}",
        String::from_utf8_lossy(&generated.stderr)
    );
    Ok(generated.stdout)
}

fn song_key(platform: &str, id: u32) -> String {
    if platform == "kg" {
        format!("{id:032X}")
    } else {
        id.to_string()
    }
}

/// 保留上游各自的原生字段，由真实 musicSdk JS 和 Rust 归一化，不直接伪造协议 Track。
fn platform_search(platform: &str) -> Value {
    let songs: Vec<Value> = SONGS
        .iter()
        .map(|(id, name)| match platform {
            "wy" => json!({"baseInfo":{"simpleSongData":{"id":id,"name":name,"ar":[{"id":42,"name":"联合测试歌手"}],"al":{"id":77,"name":"联合测试专辑","picUrl":null},"dt":2000,"l":{"size":1000},"h":{"size":2000},"sq":{"size":3000},"privilege":{"maxbr":999000}}}}),
            "tx" => json!({"id":id,"mid":id.to_string(),"name":name,"interval":2,"singer":[{"id":42,"mid":"42","name":"联合测试歌手"}],"album":{"id":77,"mid":"77","name":"联合测试专辑"},"file":{"media_mid":format!("MEDIA{id}"),"size_128mp3":1000,"size_320mp3":2000,"size_flac":3000}}),
            "kw" => json!({"MUSICRID":format!("MUSIC_{id}"),"SONGNAME":name,"ARTIST":"联合测试歌手","ARTISTID":"42","ALBUM":"联合测试专辑","ALBUMID":"77","DURATION":"2","N_MINFO":"level:1,bitrate:128,format:mp3,size:1mb;level:1,bitrate:320,format:mp3,size:2mb;level:1,bitrate:2000,format:flac,size:3mb"}),
            "kg" => json!({"Audioid":id,"FileHash":song_key("kg",*id),"SongName":name,"Singers":[{"id":42,"name":"联合测试歌手"}],"AlbumName":"联合测试专辑","AlbumID":"77","Duration":2,"Grp":[],"FileSize":1000,"HQFileSize":2000,"HQFileHash":format!("HQ{id}"),"SQFileSize":3000,"SQFileHash":format!("SQ{id}"),"ResFileSize":0}),
            "mg" => json!({"songId":id.to_string(),"copyrightId":format!("COPYRIGHT{id}"),"name":name,"singerList":[{"id":"42","name":"联合测试歌手"}],"album":"联合测试专辑","albumId":"77","duration":2,"img3":null,"audioFormats":[{"formatType":"PQ","asize":1000},{"formatType":"HQ","asize":2000},{"formatType":"SQ","asize":3000}]}),
            _ => unreachable!("没有该官方平台的本地样本"),
        })
        .collect();
    match platform {
        "wy" => json!({"code":200,"data":{"resources":songs,"totalCount":5}}),
        "tx" => {
            json!({"code":0,"req":{"code":0,"data":{"body":{"item_song":songs},"meta":{"estimate_sum":5}}}})
        }
        "kw" => json!({"TOTAL":"5","SHOW":"1","abslist":songs}),
        "kg" => json!({"error_code":0,"data":{"total":5,"lists":songs}}),
        "mg" => json!({"code":"000000","songResultData":{"resultList":[songs],"totalCount":"5"}}),
        _ => unreachable!("没有该官方平台的本地响应"),
    }
}

fn json_response(value: Value) -> Response {
    Response::builder()
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(&value).unwrap()))
        .unwrap()
}

fn audio_response(state: &UpstreamState, request: &Fetch) -> Response {
    let (data, mime, etag) = if request.path.starts_with("/audio/flac/") {
        (state.flac.as_slice(), "audio/flac", FLAC_ETAG)
    } else if request.path.starts_with("/audio/bad/") {
        // MIME 和 ID3 都伪装成音频；必须进入真实 FFmpeg 才能拒绝，不能只靠 MIME 判断。
        (
            b"ID3\x04\x00\x00\x00\x00\x00\x00<html>not audio</html>".as_slice(),
            "audio/mpeg",
            "\"bad-v1\"",
        )
    } else {
        (state.mp3.as_slice(), "audio/mpeg", MP3_ETAG)
    };
    let total = data.len();
    let range = request
        .headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok());
    let matches = request
        .headers
        .get(header::IF_RANGE)
        .is_none_or(|v| v == etag);
    let selected = range.filter(|_| matches).map(|raw| {
        let (first, last) = raw.strip_prefix("bytes=")?.split_once('-')?;
        if first.is_empty() {
            let count = last.parse::<usize>().ok().filter(|n| *n > 0)?;
            Some((total.saturating_sub(count), total - 1))
        } else {
            let start = first.parse::<usize>().ok()?;
            let end = if last.is_empty() {
                total - 1
            } else {
                last.parse::<usize>().ok()?.min(total - 1)
            };
            (start <= end && start < total).then_some((start, end))
        }
    });
    let (status, start, end) = match selected {
        None => (StatusCode::OK, 0, total - 1),
        Some(Some((start, end))) => (StatusCode::PARTIAL_CONTENT, start, end),
        Some(None) => {
            return Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{total}"))
                .body(Body::empty())
                .unwrap();
        }
    };
    let mut response = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_LENGTH, (end - start + 1).to_string())
        .header(header::ETAG, etag)
        .header(header::LAST_MODIFIED, "Wed, 02 Dec 2026 00:00:00 GMT")
        .header(header::ACCEPT_RANGES, "bytes");
    if status == StatusCode::PARTIAL_CONTENT {
        response = response.header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{total}"),
        );
    }
    response
        .body(if request.method == Method::HEAD {
            Body::empty()
        } else {
            Body::from(data[start..=end].to_vec())
        })
        .unwrap()
}

async fn upstream(State(state): State<UpstreamState>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, 2 * 1024 * 1024).await.unwrap();
    let host = parts
        .headers
        .get(header::HOST)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let fetch = Fetch {
        method: parts.method,
        host: host.clone(),
        path: parts.uri.to_string(),
        headers: parts.headers,
        body: body.to_vec(),
    };
    state.requests.lock().unwrap().push(fetch.clone());
    let path = parts.uri.path();
    let query: HashMap<String, String> =
        reqwest::Url::parse(&format!("http://offline.test{}", parts.uri))
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect();
    if path.starts_with("/audio/") && host == state.base.trim_start_matches("http://") {
        return audio_response(&state, &fetch);
    }
    if host == "lx.offline.test" && path == "/source-url" && fetch.method == Method::GET {
        let source = &query["source"];
        let key = &query["key"];
        let format = &query["format"];
        assert!(PLATFORMS.contains(&source.as_str()), "洛雪收到非官方平台");
        assert!(
            ["mp3", "flac", "bad"].contains(&format.as_str()),
            "洛雪没有选择测试格式"
        );
        return json_response(
            json!({"url":format!("{}/audio/{format}/{source}/{key}.misleading",state.base)}),
        );
    }
    if host == "chksz.offline.test" && path == "/api/163_music" && fetch.method == Method::GET {
        assert_eq!(query["apikey"], API_KEY, "兜底密钥没有进入真实插件请求");
        assert_eq!(query["id"], "104", "兜底误用平台 songId 或另一首歌");
        assert_eq!(query["type"], "json");
        assert_eq!(query["level"], "exhigh");
        assert_eq!(fetch.headers[header::ACCEPT], "application/json");
        return json_response(
            json!({"code":200,"data":{"url":format!("{}/audio/mp3/chksz/104.misleading",state.base),"level":"exhigh"}}),
        );
    }
    let platform = match (host.as_str(), path, &fetch.method) {
        ("interface.music.163.com", "/eapi/batch", &Method::POST) => {
            assert!(
                fetch.body.starts_with(b"params="),
                "网易云没有执行真实 EAPI 加密请求"
            );
            Some("wy")
        }
        ("u.y.qq.com", "/cgi-bin/musicu.fcg", &Method::POST) => {
            let request: Value = serde_json::from_slice(&fetch.body).unwrap();
            assert_eq!(request["req"]["module"], "music.search.SearchCgiService");
            assert_eq!(request["req"]["method"], "DoSearchForQQMusicMobile");
            Some("tx")
        }
        ("search.kuwo.cn", "/r.s", &Method::GET) => Some("kw"),
        ("songsearch.kugou.com", "/song_search_v2", &Method::GET) => Some("kg"),
        ("jadeite.migu.cn", "/music_search/v3/search/searchAll", &Method::GET) => {
            assert!(
                fetch.headers.contains_key("sign"),
                "咪咕请求没有执行真实签名"
            );
            Some("mg")
        }
        _ => None,
    };
    if let Some(platform) = platform {
        return json_response(platform_search(platform));
    }
    state
        .unexpected
        .lock()
        .unwrap()
        .push(format!("{} {host}{path}", fetch.method));
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .body(Body::empty())
        .unwrap()
}

fn allowed_target(host: &str, port: u16, address: SocketAddr) -> bool {
    (host == address.ip().to_string() && port == address.port())
        || (port == 80
            && [
                "interface.music.163.com",
                "search.kuwo.cn",
                "lx.offline.test",
                "chksz.offline.test",
            ]
            .contains(&host))
        || (port == 443
            && ["u.y.qq.com", "songsearch.kugou.com", "jadeite.migu.cn"].contains(&host))
}

async fn socks(
    mut client: TcpStream,
    address: SocketAddr,
    tls: TlsAcceptor,
    targets: Arc<Mutex<Vec<(String, u16)>>>,
) -> Result<()> {
    let mut greeting = [0; 2];
    client.read_exact(&mut greeting).await?;
    ensure!(greeting[0] == 5, "测试代理只接受 SOCKS5");
    let mut methods = vec![0; usize::from(greeting[1])];
    client.read_exact(&mut methods).await?;
    ensure!(methods.contains(&0), "测试代理不接受认证");
    client.write_all(&[5, 0]).await?;
    let mut request = [0; 4];
    client.read_exact(&mut request).await?;
    ensure!(request[..3] == [5, 1, 0], "测试代理只接受 CONNECT");
    let host = match request[3] {
        1 => {
            let mut ip = [0; 4];
            client.read_exact(&mut ip).await?;
            Ipv4Addr::from(ip).to_string()
        }
        3 => {
            let length = usize::from(client.read_u8().await?);
            let mut domain = vec![0; length];
            client.read_exact(&mut domain).await?;
            String::from_utf8(domain)?
        }
        4 => {
            let mut ip = [0; 16];
            client.read_exact(&mut ip).await?;
            Ipv6Addr::from(ip).to_string()
        }
        _ => anyhow::bail!("无效的 SOCKS5 地址类型"),
    };
    let port = client.read_u16().await?;
    targets.lock().unwrap().push((host.clone(), port));
    if !allowed_target(&host, port, address) {
        client.write_all(&[5, 2, 0, 1, 127, 0, 0, 1, 0, 0]).await?;
        anyhow::bail!("联合联调出现未声明的出站目标 {host}:{port}");
    }
    client.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0]).await?;
    // 永远不连接目标域名、不解析其 DNS；HTTPS 也只在本代理终止，再转发本地 HTTP。
    let mut server = TcpStream::connect(address).await?;
    if port == 443 {
        let mut client = tls.accept(client).await?;
        tokio::io::copy_bidirectional(&mut client, &mut server).await?;
    } else {
        tokio::io::copy_bidirectional(&mut client, &mut server).await?;
    }
    Ok(())
}

impl Offline {
    async fn start() -> Result<Self> {
        let mp3 = Arc::new(generate_audio("mp3").await?);
        let flac = Arc::new(generate_audio("flac").await?);
        let http = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let address = http.local_addr()?;
        let state = UpstreamState {
            base: format!("http://{address}"),
            mp3,
            flac,
            requests: Arc::default(),
            unexpected: Arc::default(),
        };
        let app = Router::new().fallback(upstream).with_state(state.clone());
        let http_task = tokio::spawn(async move {
            axum::serve(http, app).await.unwrap();
        });
        // musicSdk 原有 needle 请求显式 rejectUnauthorized=false；不修改插件的 TLS 策略。
        let certificate = rcgen::generate_simple_self_signed(vec!["offline.test".into()])?;
        let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(
            vec![certificate.cert.der().clone()],
            PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der()).into(),
        )?;
        let tls = TlsAcceptor::from(Arc::new(tls));
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let proxy = format!("socks5h://{}", listener.local_addr()?);
        let targets: Arc<Mutex<Vec<(String, u16)>>> = Arc::default();
        let captured = targets.clone();
        let proxy_task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let (client, _) = accepted.unwrap();
                        connections.spawn(socks(client, address, tls.clone(), captured.clone()));
                    }
                    Some(result) = connections.join_next(), if !connections.is_empty() => {
                        // 解码只取前缀、HEAD 和取消都会主动关闭隧道；目标白名单另行严格核对。
                        result.expect("本地代理连接任务不能崩溃").ok();
                    }
                }
            }
        });
        Ok(Self {
            state,
            proxy,
            targets,
            http_task,
            proxy_task,
        })
    }

    fn assert_offline(&self) -> Result<()> {
        let address: SocketAddr = self.state.base.trim_start_matches("http://").parse()?;
        let targets = self.targets.lock().unwrap();
        ensure!(!targets.is_empty(), "真实插件没有使用本地代理");
        ensure!(
            targets
                .iter()
                .all(|(host, port)| allowed_target(host, *port, address)),
            "出现未声明的出站目标：{targets:?}"
        );
        for host in [
            "interface.music.163.com",
            "u.y.qq.com",
            "search.kuwo.cn",
            "songsearch.kugou.com",
            "jadeite.migu.cn",
            "lx.offline.test",
            "chksz.offline.test",
        ] {
            ensure!(
                targets.iter().any(|(target, _)| target == host),
                "真实出站没有经过 {host} 的代理隧道"
            );
            ensure!(
                self.state
                    .requests
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|request| request.host == host),
                "{host} 没有将真实 HTTP 请求送达本地模拟上游"
            );
        }
        ensure!(
            self.state.unexpected.lock().unwrap().is_empty(),
            "未模拟的原生上游请求：{:?}",
            self.state.unexpected.lock().unwrap()
        );
        ensure!(
            !self.http_task.is_finished() && !self.proxy_task.is_finished(),
            "离线服务器提前退出"
        );
        for fetch in self
            .state
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.path.starts_with("/audio/"))
        {
            ensure!(
                !fetch.headers.contains_key(header::AUTHORIZATION)
                    && !fetch.headers.contains_key(header::COOKIE)
                    && !fetch
                        .headers
                        .keys()
                        .any(|name| name.as_str().starts_with("x-lxsc-")),
                "音频上游收到客户端凭据或宿主内部指令"
            );
            ensure!(
                !format!("{:?}", fetch.headers).contains(PASSWORD),
                "客户端口令泄漏到上游"
            );
        }
        Ok(())
    }
}

fn official(id: &str) -> (&'static str, &'static str) {
    match id {
        "lx" => (
            include_str!("../../../plugins/sources/lx/plugin.json"),
            env!("CARGO_BIN_EXE_full-stack-lx"),
        ),
        "chksz" => (
            include_str!("../../../plugins/sources/chksz/plugin.json"),
            env!("CARGO_BIN_EXE_full-stack-chksz"),
        ),
        "musicsdk" => (
            include_str!("../../../plugins/platforms/musicsdk/plugin.json"),
            env!("CARGO_BIN_EXE_full-stack-musicsdk"),
        ),
        "subsonic" => (
            include_str!("../../../plugins/services/subsonic/plugin.json"),
            env!("CARGO_BIN_EXE_full-stack-subsonic"),
        ),
        "fnmusic" => (
            include_str!("../../../plugins/services/fnmusic/plugin.json"),
            env!("CARGO_BIN_EXE_full-stack-fnmusic"),
        ),
        _ => unreachable!("联合测试只运行官方插件"),
    }
}

fn target() -> Result<&'static str> {
    match env::consts::ARCH {
        "x86_64" => Ok(LINUX_AMD64),
        "aarch64" => Ok(LINUX_ARM64),
        other => anyhow::bail!("没有 {other} 的官方插件入口"),
    }
}

fn stage(data: &Path, id: &str) -> Result<PathBuf> {
    let (raw, binary) = official(id);
    let manifest: Manifest = serde_json::from_str(raw)?;
    manifest.validate()?;
    ensure!(manifest.id == id, "官方清单身份错误");
    let directory = data
        .join("plugins")
        .join(manifest.kind.directory())
        .join(id);
    let entry = directory.join(&manifest.entry[target()?]);
    fs::create_dir_all(entry.parent().context("官方入口没有父目录")?)?;
    fs::copy(binary, &entry)?;
    fs::set_permissions(&entry, fs::Permissions::from_mode(0o755))?;
    fs::write(directory.join("plugin.json"), raw)?;
    Ok(entry)
}

async fn ready(host: &Host, ids: &[&str]) -> Result<BTreeMap<String, u32>> {
    timeout(WAIT, async {
        loop {
            let mut pids = BTreeMap::new();
            for id in ids {
                if let Some(status) = host.supervisor().status(id)
                    && status.state == PluginState::Ready
                    && let Some(pid) = status.pid
                {
                    pids.insert((*id).to_owned(), pid);
                }
            }
            if pids.len() == ids.len() {
                ensure!(
                    pids.values().copied().collect::<HashSet<_>>().len() == ids.len(),
                    "插件没有以不同子进程运行"
                );
                ensure!(
                    pids.values().all(|pid| *pid != std::process::id()
                        && Path::new(&format!("/proc/{pid}/exe")).exists()),
                    "官方插件缺少真实编译进程"
                );
                return Ok(pids);
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .context("五插件首次握手或热安装未达到 Ready")?
}

struct Fixture {
    directory: TempDir,
    host: Host,
    client: Client,
    base: String,
    cookie: String,
}

async fn json_response_from(request: RequestBuilder, expected: StatusCode) -> Result<Value> {
    let (client, request) = request.build_split();
    let request = request?;
    // 只输出方法和路径，不把协议查询串中的认证信息带进测试错误。
    let endpoint = format!("{} {}", request.method(), request.url().path());
    let response = client
        .execute(request)
        .await
        .with_context(|| format!("{endpoint} 请求失败"))?;
    let status = response.status();
    let text = response.text().await?;
    ensure!(
        status == expected,
        "{endpoint} 应为 {expected}，实际 {status}：{text}"
    );
    serde_json::from_str(&text).with_context(|| format!("{endpoint} 没有返回 JSON"))
}

impl Fixture {
    async fn start(offline: &Offline) -> Result<Self> {
        let directory = tempfile::Builder::new()
            .prefix("full-stack-")
            .tempdir_in("/tmp")?;
        for id in &PLUGINS[..4] {
            stage(directory.path(), id)?;
        }
        let db = Db::open(directory.path()).await?;
        // 在启动后台任务前关闭默认触网回落和榜单预热，不依赖请求先后时序。
        for (key, value) in [
            ("customLyricsURL", "\"\""),
            ("customCoverURL", "\"\""),
            ("showBoards", "false"),
            ("networkAllowPrivate", "true"),
            ("networkMaxConcurrent", "16"),
            ("networkTimeoutMs", "3000"),
            ("searchSources", "[\"wy\",\"tx\",\"kw\",\"kg\",\"mg\"]"),
            ("streamMode", "\"proxy\""),
            ("coverMode", "\"proxy\""),
            ("urlCacheTTL", "86400"),
        ] {
            db.set_setting(key, value).await?;
        }
        let host = Host::start(Config {
            data_dir: directory.path().to_owned(),
            listen: "127.0.0.1:0".into(),
            admin_password: PASSWORD.into(),
            proxy: Some(offline.proxy.clone()),
            plugin_index: format!("{}/index.json", offline.state.base),
            ..Config::default()
        })
        .await?;
        let base = format!("http://{}", host.local_addr());
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(40))
            .build()?;
        let login = client
            .post(format!("{base}/web/api/auth/login"))
            .header(header::ORIGIN, &base)
            .json(&json!({"username":"admin","password":PASSWORD}))
            .send()
            .await?;
        ensure!(login.status() == StatusCode::OK, "真实网页管理员登录失败");
        let cookie = login
            .headers()
            .get(header::SET_COOKIE)
            .context("管理员登录没有 Cookie")?
            .to_str()?
            .split(';')
            .next()
            .context("Cookie 为空")?
            .to_owned();
        ensure!(
            login.json::<Value>().await?["user"]["id"] == 1,
            "管理员身份不正确"
        );
        Ok(Self {
            directory,
            host,
            client,
            base,
            cookie,
        })
    }
    fn web(&self, method: Method, path: &str) -> RequestBuilder {
        self.client
            .request(method, format!("{}/web/api{path}", self.base))
            .header(header::COOKIE, &self.cookie)
            .header(header::ORIGIN, &self.base)
            .header("sec-fetch-site", "same-origin")
            .header(header::CONTENT_TYPE, "application/json")
    }
    async fn web_json(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value> {
        let mut request = self.web(method, path);
        if let Some(body) = body {
            request = request.json(&body);
        }
        json_response_from(request, StatusCode::OK).await
    }
    fn subsonic(&self, method: Method, mount: &str, endpoint: &str) -> RequestBuilder {
        self.client
            .request(method, format!("{}{mount}/rest/{endpoint}", self.base))
            .query(&[
                ("u", "admin"),
                ("p", PASSWORD),
                ("f", "json"),
                ("c", "联合 Subsonic 客户端"),
            ])
    }
    async fn subsonic_json(
        &self,
        mount: &str,
        endpoint: &str,
        query: &[(&str, &str)],
    ) -> Result<Value> {
        let root = json_response_from(
            self.subsonic(Method::GET, mount, endpoint).query(query),
            StatusCode::OK,
        )
        .await?;
        ensure!(
            root["subsonic-response"]["status"] == "ok",
            "真实 Subsonic 返回协议错误：{root}"
        );
        Ok(root["subsonic-response"].clone())
    }
    fn fnmusic(&self, method: Method, mount: &str, path: &str, token: &str) -> RequestBuilder {
        let request = self
            .client
            .request(method, format!("{}{mount}/music/api/v1{path}", self.base))
            .header(header::ORIGIN, &self.base)
            .header("sec-fetch-site", "same-origin");
        if token.is_empty() {
            request
        } else {
            request.bearer_auth(token)
        }
    }
}

async fn fnmusic_json(request: RequestBuilder) -> Result<Value> {
    let value = json_response_from(request, StatusCode::OK).await?;
    ensure!(
        value["code"] == 0 && value["msg"] == "ok",
        "真实飞牛协议返回错误：{value}"
    );
    Ok(value["data"].clone())
}

fn no_private(value: &Value) -> bool {
    match value {
        Value::Array(values) => values.iter().all(no_private),
        Value::Object(values) => !values.contains_key("extra") && values.values().all(no_private),
        _ => true,
    }
}

async fn mounts_and_install(f: &Fixture) -> Result<BTreeMap<String, u32>> {
    let before = ready(&f.host, &PLUGINS[..4]).await?;
    let spa = f.client.get(format!("{}/web/", f.base)).send().await?;
    ensure!(
        spa.status() == StatusCode::OK
            && spa.headers()[header::CONTENT_TYPE] == "text/html; charset=utf-8",
        "真实 Vue SPA 没有挂载"
    );
    let html = spa.text().await?;
    ensure!(
        html == include_str!("../../../crates/lxsc-host/assets/web/index.html")
            && html.contains("<div id=\"app\"></div>"),
        "返回了占位页面而非真实 Vue SPA"
    );
    let script = html
        .split("<script type=\"module\" crossorigin src=\"")
        .nth(1)
        .and_then(|tail| tail.split('"').next())
        .context("SPA 没有构建后的模块脚本")?;
    ensure!(
        script.starts_with("/web/assets/"),
        "SPA 的脚本基址没有 /web 前缀"
    );
    let script = f.client.get(format!("{}{script}", f.base)).send().await?;
    ensure!(
        script.status() == StatusCode::OK
            && script.headers()[header::CONTENT_TYPE] == "text/javascript; charset=utf-8"
            && script.bytes().await?.len() > 1000,
        "真实 SPA 构建资源无法读取"
    );
    ensure!(
        f.client
            .get(format!("{}/web/library", f.base))
            .send()
            .await?
            .text()
            .await?
            == html,
        "SPA 页面路由没有正确回落"
    );
    ensure!(
        f.client
            .get(format!("{}/music/api/v1/initialization/state", f.base))
            .send()
            .await?
            .status()
            == StatusCode::NOT_FOUND,
        "飞牛未确认安装前已挂载"
    );
    let package = tempfile::tempdir_in("/tmp")?;
    let source = package.path().join("source");
    fs::create_dir(&source)?;
    let (raw, binary) = official("fnmusic");
    let mut manifest: Manifest = serde_json::from_str(raw)?;
    manifest.entry.retain(|key, _| key == target().unwrap());
    fs::write(source.join("plugin.json"), serde_json::to_vec(&manifest)?)?;
    let output = package.path().join("fnmusic.tar.gz");
    let built =
        Command::new(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/package-plugin"))
            .arg(source)
            .arg(binary)
            .arg(&output)
            .arg(target()?)
            .kill_on_drop(true)
            .output()
            .await?;
    ensure!(
        built.status.success(),
        "正式飞牛插件打包失败：{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let preview = json_response_from(
        f.client
            .post(format!("{}/web/api/plugins/install/upload/preview", f.base))
            .header(header::COOKIE, &f.cookie)
            .header(header::ORIGIN, &f.base)
            .header("sec-fetch-site", "same-origin")
            .header(header::CONTENT_TYPE, "application/gzip")
            .body(fs::read(output)?),
        StatusCode::OK,
    )
    .await?;
    ensure!(
        preview["plugin"]["id"] == "fnmusic" && preview["plugin"]["origin"] == "upload",
        "上传预检没有识别官方飞牛包"
    );
    ensure!(
        f.host.supervisor().status("fnmusic").is_none(),
        "预检提前启动了插件"
    );
    ensure!(
        ready(&f.host, &PLUGINS[..4]).await? == before,
        "预检导致原有插件重启"
    );
    let installed = f
        .web_json(
            Method::POST,
            "/plugins/install/confirm",
            Some(json!({"confirmToken":preview["confirmToken"]})),
        )
        .await?;
    ensure!(
        installed["plugin"]["state"] == "ready",
        "热确认没有等到飞牛 Ready"
    );
    let all = ready(&f.host, &PLUGINS).await?;
    for (id, pid) in before {
        ensure!(all[&id] == pid, "热安装意外重启了 {id}");
    }
    for id in PLUGINS {
        let pid = all[id];
        let manifest: Manifest = serde_json::from_str(official(id).0)?;
        let staged = f
            .directory
            .path()
            .join("plugins")
            .join(manifest.kind.directory())
            .join(id)
            .join(&manifest.entry[target()?]);
        ensure!(
            fs::read_link(format!("/proc/{pid}/exe"))? == staged,
            "{id} 没有执行安装目录中的真实二进制"
        );
        ensure!(
            fs::read(&staged)? == fs::read(official(id).1)?,
            "{id} 没有使用官方入口编译产物"
        );
    }
    let services = f.web_json(Method::GET, "/plugins/services", None).await?;
    ensure!(
        services["installedCount"] == 5,
        "客户端接入说明未统计全部官方插件"
    );
    let items = services["items"]
        .as_array()
        .context("客户端接入说明没有列表")?;
    ensure!(items.len() == 2, "两种协议没有同时列入客户端接入说明");
    for (id, roots) in [
        ("subsonic", json!(["/rest"])),
        ("fnmusic", json!(["/music", "/trimcon"])),
    ] {
        let service = items
            .iter()
            .find(|value| value["id"] == id)
            .context("缺少官方服务接入说明")?;
        ensure!(
            service["state"] == "ready"
                && service["segment"] == id
                && service["rootMount"] == true
                && service["rootPaths"] == roots,
            "{id} 挂载说明不准确：{service}"
        );
        ensure!(
            service.get("pid").is_none() && service.get("settings").is_none(),
            "接入说明泄漏管理员字段"
        );
    }
    for mount in ["", "/subsonic"] {
        f.subsonic_json(mount, "ping.view", &[]).await?;
    }
    let mut server_id = String::new();
    for mount in ["", "/fnmusic"] {
        let response = f
            .client
            .get(format!("{}{mount}/trimcon", f.base))
            .send()
            .await?;
        ensure!(response.status() == StatusCode::OK, "飞牛 trimcon 挂载失败");
        let id = response.text().await?;
        ensure!(
            id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "服务器标识无效"
        );
        if server_id.is_empty() {
            server_id = id.clone();
        }
        ensure!(id == server_id, "两处挂载没有共享 serverId");
        let config = fnmusic_json(f.fnmusic(Method::GET, mount, "/sys/config", "")).await?;
        ensure!(
            config["serverGUID"] == server_id,
            "trimcon 与服务配置的 serverId 不同"
        );
    }
    let db = Db::open(f.directory.path()).await?;
    ensure!(
        db.server_id().await? == server_id,
        "飞牛标识没有来自真实宿主"
    );
    let settings = f.web_json(Method::GET, "/settings", None).await?;
    ensure!(
        settings["settings"]["customLyricsURL"] == ""
            && settings["settings"]["customCoverURL"] == ""
            && settings["settings"]["networkAllowPrivate"] == true,
        "离线出站设置未生效"
    );
    let platforms = f.web_json(Method::GET, "/catalog/platforms", None).await?;
    ensure!(
        platforms["items"]
            .as_array()
            .context("缺少网页平台列表")?
            .iter()
            .map(|item| item["id"].as_str().unwrap())
            .collect::<Vec<_>>()
            == PLATFORMS,
        "五平台没有由真实官方清单挂载"
    );
    Ok(all)
}

async fn configure_sources(
    f: &Fixture,
    original: &BTreeMap<String, u32>,
) -> Result<(String, String)> {
    let manifest: Manifest = serde_json::from_str(official("chksz").0)?;
    let entry = f
        .directory
        .path()
        .join("plugins/sources/chksz")
        .join(&manifest.entry[target()?]);
    let quote = |value: &str| format!("'{}'", value.replace('\'', "'\\''"));
    let executable = env::current_exe()?;
    let replacement = entry.with_extension("offline");
    fs::write(
        &replacement,
        format!(
            "#!/bin/sh\nexport {CHKSZ_ENV}={}\nexec {} --exact 联调兜底插件辅助进程 --nocapture\n",
            quote(CHKSZ_BASE),
            quote(executable.to_str().context("辅助进程路径不是 UTF-8")?)
        ),
    )?;
    fs::set_permissions(&replacement, fs::Permissions::from_mode(0o755))?;
    // Linux 不允许原地截断运行中的二进制；原子替换后再由真实生命周期接口重启。
    fs::rename(replacement, entry)?;
    f.web_json(Method::POST, "/plugins/chksz/restart", Some(json!({})))
        .await?;
    let pids = ready(&f.host, &PLUGINS).await?;
    ensure!(
        pids["chksz"] != original["chksz"],
        "ChKSz 没有重新进入离线真实实现"
    );
    for id in ["lx", "musicsdk", "subsonic", "fnmusic"] {
        ensure!(pids[id] == original[id], "配置离线兜底重启了其他插件");
    }
    ensure!(
        fs::read_link(format!("/proc/{}/exe", pids["chksz"]))? == executable,
        "ChKSz 没有以真实独立辅助进程运行"
    );
    let sources = timeout(WAIT, async {
        loop {
            let sources = f.web_json(Method::GET, "/sources", None).await?;
            if sources["items"].as_array().unwrap().iter().any(|item| {
                item["id"] == "chksz" && !item["instances"].as_array().unwrap().is_empty()
            }) {
                return Ok::<_, anyhow::Error>(sources);
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await??;
    let fallback = &sources["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == "chksz")
        .unwrap()["instances"][0];
    ensure!(
        fallback["state"] == "unconfigured" && fallback["fields"]["apiKey"]["isSet"] == false,
        "未配置的兜底不是草稿"
    );
    ensure!(
        fallback["role"] == "normal",
        "清单声明的兜底不应替管理员生效"
    );
    let fallback_id = fallback["id"]
        .as_str()
        .context("没有自动创建兜底实例")?
        .to_owned();
    let configured = f
        .web_json(
            Method::PATCH,
            &format!("/sources/instances/{fallback_id}"),
            Some(json!({
                "fields":{"apiKey":API_KEY},
                "dispatch":{"default":{"role":"fallback"},"tx":{"role":"fallback"}}
            })),
        )
        .await?;
    ensure!(
        configured["state"] == "ready"
            && configured["fields"]["apiKey"]["isSet"] == true
            && !configured.to_string().contains(API_KEY),
        "真实兜底配置或密钥脱敏失败"
    );
    let script = r#"
/** @name 全栈离线音源 @description 验证原生平台附带数据和本地真实音频 */
lx.on('request', ({source, action, info}) => {
    if (action !== 'musicUrl') throw new Error('联合测试只请求取链');
    const track = info.musicInfo;
    if (!track.name || !track.songmid) throw new Error('缺少真实 musicSdk 附带数据');
    if (track.name === '离线兜底曲目' || (track.name === '离线换平台曲目' && source === 'wy')) {
        throw Object.assign(new Error('普通源确定没有此曲目'), {code:'ENOENT'});
    }
    if (track.name === '离线降档曲目' && info.type === 'flac') {
        throw Object.assign(new Error('无此音质'), {code:'ENOQUALITY'});
    }
    const format = track.name === '离线伪音频曲目' && info.type === 'flac'
        ? 'bad' : info.type === 'flac' ? 'flac' : 'mp3';
    const url = 'http://lx.offline.test/source-url?source=' + encodeURIComponent(source)
        + '&key=' + encodeURIComponent(track.songmid) + '&format=' + format;
    return new Promise((resolve,reject) => lx.request(url,{method:'get',timeout:2000},(error,response,body) => {
        if (error || !response || response.statusCode !== 200 || !body || !body.url) {
            reject(error || new Error('离线上游响应无效'));
        } else resolve(body.url);
    }));
});
const sources = {};
for (const platform of ['wy','tx','kw','kg','mg']) sources[platform] = {actions:['musicUrl'],qualitys:['128k','320k','flac']};
lx.send('inited',{sources});
"#;
    let normal = f.web_json(Method::POST,"/sources/instances",Some(json!({"pluginId":"lx","name":"联合离线洛雪音源","payloadB64":STANDARD.encode(script),"enabled":true}))).await?;
    ensure!(
        normal["state"] == "ready"
            && normal["capabilities"]
                .as_array()
                .context("没有洛雪装载能力")?
                .len()
                == 5,
        "真实洛雪脚本没有装载五平台能力"
    );
    ensure!(normal.get("payloadB64").is_none(), "脚本正文被管理接口回显");
    Ok((
        normal["id"].as_str().context("缺少洛雪实例 ID")?.into(),
        fallback_id,
    ))
}

struct Shared {
    playlist_id: String,
    playlist_guid: String,
    token: String,
    guids: BTreeMap<String, String>,
}

async fn metadata_library_cover(f: &Fixture) -> Result<Shared> {
    let query = [
        ("query", "离线"),
        ("songCount", "25"),
        ("artistCount", "0"),
        ("albumCount", "0"),
    ];
    let root = f.subsonic_json("", "search3.view", &query).await?;
    let mounted = f.subsonic_json("/subsonic", "search3.view", &query).await?;
    ensure!(
        root["searchResult3"] == mounted["searchResult3"],
        "Subsonic 双挂载搜索结果不一致"
    );
    let songs = root["searchResult3"]["song"]
        .as_array()
        .context("真实五平台搜索没有歌曲数组")?;
    ensure!(
        songs.len() == 25,
        "真实五平台搜索未完整返回模拟曲目：{root}"
    );
    let mut ids = Vec::new();
    for song in songs {
        let id = song["id"]
            .as_str()
            .context("Subsonic 搜索没有宿主 ID")?
            .to_owned();
        ensure!(
            song["artist"] == "联合测试歌手"
                && song["album"] == "联合测试专辑"
                && song["duration"] == 2,
            "跨协议元数据没有正确归一化"
        );
        let track = f
            .web_json(
                Method::POST,
                "/catalog/track",
                Some(json!({"id":id,"localOnly":true})),
            )
            .await?;
        ensure!(
            no_private(&track)
                && track["track"]["durationMs"] == 2000
                && track["track"]["artists"][0]["id"] == "42"
                && track["track"]["album"]["id"] == "77"
                && track["track"]["qualities"] == json!(["128k", "320k", "flac"]),
            "真实平台公共元数据或 extra 边界错误：{track}"
        );
        ids.push(id);
    }
    let expected: HashSet<_> = PLATFORMS
        .into_iter()
        .flat_map(|platform| {
            SONGS
                .into_iter()
                .map(move |(id, _)| format!("tr-{platform}-{}", song_key(platform, id)))
        })
        .collect();
    ensure!(
        ids.iter().cloned().collect::<HashSet<_>>() == expected,
        "搜索混入夹具平台或丢失某个官方平台"
    );
    let db = Db::open(f.directory.path()).await?;
    let before: i64 = db
        .main_read(|tx| Ok(tx.query_row("SELECT count(*) FROM tracks", [], |row| row.get(0))?))
        .await?;
    ensure!(before == 0, "仅浏览元数据被提前写入长期资料库");
    let mut form = vec![
        ("u", "admin"),
        ("p", PASSWORD),
        ("f", "json"),
        ("c", "联合 Subsonic 客户端"),
        ("name", "全插件共享歌单"),
        ("public", "false"),
    ];
    form.extend(ids.iter().map(|id| ("songId", id.as_str())));
    let created = json_response_from(
        f.client
            .post(format!("{}/subsonic/rest/createPlaylist.view", f.base))
            .header(header::ORIGIN, &f.base)
            .form(&form),
        StatusCode::OK,
    )
    .await?;
    let created = &created["subsonic-response"];
    ensure!(
        created["status"] == "ok" && created["playlist"]["songCount"] == 25,
        "Subsonic 没有整批写入共享歌单：{created}"
    );
    let playlist_id = created["playlist"]["id"]
        .as_str()
        .context("共享歌单没有宿主 ID")?
        .to_owned();
    let playlist = f
        .web_json(
            Method::GET,
            &format!("/library/playlists/{playlist_id}"),
            None,
        )
        .await?;
    ensure!(
        playlist["playlist"]["trackIds"] == json!(ids)
            && playlist["playlist"]["ownerId"] == 1
            && playlist["playlist"]["durationMs"] == 50000,
        "歌单没有保序持久化到同一宿主资料库"
    );
    let login = f
        .fnmusic(Method::POST, "", "/user/password-login", "")
        .json(&json!({"username":"admin","password":PASSWORD}))
        .send()
        .await?;
    ensure!(
        login.status() == StatusCode::OK
            && login.headers()[header::SET_COOKIE]
                .to_str()?
                .contains("Path=/music;"),
        "飞牛同用户登录失败"
    );
    let login: Value = login.json().await?;
    ensure!(login["code"] == 0, "飞牛登录返回协议错误");
    let token = login["data"]["userToken"]
        .as_str()
        .context("飞牛没有签发用户令牌")?
        .to_owned();
    let user = fnmusic_json(f.fnmusic(Method::GET, "/fnmusic", "/user/me", &token)).await?;
    ensure!(
        user["name"] == "admin" && user["role"] == "admin",
        "飞牛与网页登录不是同一宿主用户"
    );
    let listed = fnmusic_json(f.fnmusic(Method::GET, "", "/playlist/list", &token)).await?;
    ensure!(
        listed["total"] == 1
            && listed["list"][0]["name"] == "全插件共享歌单"
            && listed["list"][0]["trackCount"] == 25,
        "飞牛没有立即看到 Subsonic 歌单：{listed}"
    );
    let playlist_guid = listed["list"][0]["guid"]
        .as_str()
        .context("共享歌单没有飞牛 GUID")?
        .to_owned();
    let detail = fnmusic_json(
        f.fnmusic(
            Method::GET,
            "/fnmusic",
            "/track/playlist-detail/list",
            &token,
        )
        .query(&[("playlistGUID", &playlist_guid)]),
    )
    .await?;
    let tracks = detail["list"].as_array().context("飞牛歌单没有曲目数组")?;
    ensure!(
        detail["total"] == 25 && tracks.len() == ids.len() && no_private(&detail),
        "两协议没有共享相同曲目或泄漏私有数据"
    );
    let mut guids = BTreeMap::new();
    for ((id, song), track) in ids.iter().zip(songs).zip(tracks) {
        ensure!(
            track["title"] == song["title"] && track["duration"] == 2000,
            "飞牛歌单顺序或曲目资料不一致"
        );
        let guid = track["guid"].as_str().context("飞牛曲目没有 GUID")?;
        ensure!(
            guid.len() == 32 && guid.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "飞牛曲目 GUID 无效"
        );
        guids.insert(id.clone(), guid.to_owned());
    }
    let mut picture = Cursor::new(Vec::new());
    DynamicImage::new_rgb8(48, 32).write_to(&mut picture, ImageFormat::Png)?;
    let picture = picture.into_inner();
    let uploaded = fnmusic_json(
        f.fnmusic(Method::POST, "", "/static/cover/playlist", &token)
            .header(header::CONTENT_TYPE, "image/png")
            .body(picture.clone()),
    )
    .await?;
    let cover_guid = uploaded["coverId"]
        .as_str()
        .context("飞牛上传没有封面 GUID")?;
    fnmusic_json(
        f.fnmusic(Method::POST, "/fnmusic", "/playlist/edit", &token)
            .json(&json!({"guid":playlist_guid,"name":"全插件共享歌单","coverId":cover_guid})),
    )
    .await?;
    let playlist = f
        .web_json(
            Method::GET,
            &format!("/library/playlists/{playlist_id}"),
            None,
        )
        .await?;
    let cover_id = playlist["playlist"]["coverId"]
        .as_str()
        .context("飞牛封面没有进入宿主歌单")?;
    ensure!(cover_id != cover_guid, "跨协议封面 GUID 没有正确反解");
    for mount in ["", "/subsonic"] {
        let cover = f
            .subsonic(Method::GET, mount, "getCoverArt.view")
            .query(&[("id", playlist_id.as_str())])
            .send()
            .await?;
        ensure!(
            cover.status() == StatusCode::OK
                && cover.headers()[header::CONTENT_TYPE] == "image/png"
                && cover.bytes().await?.as_ref() == picture,
            "Subsonic 没有交付飞牛上传的原始 PNG 字节"
        );
    }
    for target in [
        json!({"coverId":cover_id}),
        json!({"playlistId":playlist_id}),
    ] {
        let cover = f
            .web(Method::GET, "/cover")
            .query(&[("target", target.to_string())])
            .send()
            .await?;
        ensure!(
            cover.status() == StatusCode::OK
                && cover.headers()[header::CONTENT_TYPE] == "image/png"
                && cover.bytes().await?.as_ref() == picture,
            "网页封面没有交付同一 PNG 字节"
        );
    }
    let after = fnmusic_json(
        f.fnmusic(Method::GET, "", "/playlist/detail", &token)
            .query(&[("guid", &playlist_guid)]),
    )
    .await?;
    ensure!(after["coverId"] == cover_guid, "飞牛与宿主的封面关联不一致");
    Ok(Shared {
        playlist_id,
        playlist_guid,
        token,
        guids,
    })
}

async fn audio(
    request: RequestBuilder,
    bytes: &[u8],
    status: StatusCode,
    mime: &str,
    etag: &str,
    download: bool,
) -> Result<()> {
    let response = request.send().await?;
    ensure!(
        response.status() == status,
        "真实音频交付应为 {status}，实际 {}：{}",
        response.status(),
        response.text().await?
    );
    ensure!(
        response.headers()[header::CONTENT_TYPE] == mime
            && response.headers()[header::ETAG] == etag
            && response.headers()[header::CONTENT_LENGTH] == bytes.len().to_string()
            && response.headers()[header::ACCEPT_RANGES] == "bytes",
        "真实音频交付媒体头不完整"
    );
    ensure!(
        !response.headers().contains_key(header::LOCATION)
            && !response
                .headers()
                .keys()
                .any(|name| name.as_str().starts_with("x-lxsc-")),
        "代理音频泄漏了跳转或内部票据"
    );
    if download {
        let disposition = response
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .context("下载缺少附件文件名")?
            .to_str()?;
        ensure!(
            disposition.is_ascii()
                && disposition.starts_with("attachment;")
                && disposition.contains("filename*=UTF-8''")
                && (disposition.ends_with(".mp3") || disposition.ends_with("%2Emp3")),
            "下载文件名不依据真实 MP3 格式或没有安全编码：{disposition}"
        );
    }
    ensure!(
        response.bytes().await?.as_ref() == bytes,
        "宿主真实交付字节与 FFmpeg 生成文件不一致"
    );
    Ok(())
}

async fn media_loop(
    f: &Fixture,
    shared: &Shared,
    offline: &Offline,
    normal: &str,
    fallback: &str,
) -> Result<()> {
    let mp3 = offline.state.mp3.as_slice();
    let flac = offline.state.flac.as_slice();
    let guid = &shared.guids["tr-wy-101"];
    // HEAD 和 download 不能伪造听歌或播放诊断；两个 Subsonic 挂载都验证完整与范围字节。
    for mount in ["", "/subsonic"] {
        for endpoint in ["stream.view", "download.view"] {
            let head = f
                .subsonic(Method::HEAD, mount, endpoint)
                .query(&[("id", "tr-wy-101"), ("quality", "320k")])
                .send()
                .await?;
            ensure!(
                head.status() == StatusCode::OK
                    && head.headers()[header::CONTENT_LENGTH] == mp3.len().to_string()
                    && head.bytes().await?.is_empty(),
                "真实 Subsonic HEAD 预检未正确交付"
            );
        }
        audio(
            f.subsonic(Method::GET, mount, "download.view")
                .query(&[("id", "tr-wy-101"), ("quality", "320k")]),
            mp3,
            StatusCode::OK,
            "audio/mpeg",
            MP3_ETAG,
            true,
        )
        .await?;
        let range = f
            .subsonic(Method::GET, mount, "download.view")
            .query(&[("id", "tr-wy-101"), ("quality", "320k")])
            .header(header::RANGE, "bytes=10-99")
            .header(header::IF_RANGE, MP3_ETAG)
            .send()
            .await?;
        ensure!(
            range.status() == StatusCode::PARTIAL_CONTENT
                && range.headers()[header::CONTENT_RANGE] == format!("bytes 10-99/{}", mp3.len())
                && range.headers()[header::CONTENT_DISPOSITION]
                    .to_str()?
                    .starts_with("attachment;")
                && range.bytes().await?.as_ref() == &mp3[10..100],
            "Subsonic 下载没有精确续传或附件头"
        );
    }
    ensure!(
        f.web_json(Method::GET, "/playback/logs", None).await?["total"] == 0,
        "HEAD 或下载被误记为播放"
    );
    audio(
        f.subsonic(Method::GET, "", "stream.view")
            .query(&[("id", "tr-wy-101"), ("quality", "320k")])
            .header(header::COOKIE, &f.cookie)
            .header(header::AUTHORIZATION, "Bearer client-only-credential")
            .header("x-lxsc-request-id", "forged-internal-identifier"),
        mp3,
        StatusCode::OK,
        "audio/mpeg",
        MP3_ETAG,
        false,
    )
    .await?;
    audio(
        f.subsonic(Method::GET, "/subsonic", "stream.view")
            .query(&[("id", "tr-wy-101"), ("quality", "320k")])
            .header(header::RANGE, "bytes=10-99"),
        &mp3[10..100],
        StatusCode::PARTIAL_CONTENT,
        "audio/mpeg",
        MP3_ETAG,
        false,
    )
    .await?;
    audio(
        f.fnmusic(Method::GET, "", "/track/stream", &shared.token)
            .query(&[("guid", guid)]),
        mp3,
        StatusCode::OK,
        "audio/mpeg",
        MP3_ETAG,
        false,
    )
    .await?;
    let playlist = f
        .fnmusic(
            Method::GET,
            "/fnmusic",
            &format!("/track/hls/{guid}/preset.m3u8"),
            &shared.token,
        )
        .send()
        .await?;
    ensure!(
        playlist.status() == StatusCode::OK
            && playlist.headers()[header::CONTENT_TYPE] == "application/vnd.apple.mpegurl",
        "飞牛 HLS 清单不可读"
    );
    let playlist = playlist.text().await?;
    let expected = format!("/fnmusic/music/api/v1/track/stream/{guid}");
    ensure!(
        playlist.starts_with("#EXTM3U\n")
            && playlist.contains("#EXTINF:2.000,\n")
            && playlist
                .lines()
                .filter(|line| !line.starts_with('#') && !line.is_empty())
                .collect::<Vec<_>>()
                == [expected.as_str()],
        "飞牛 HLS 流地址丢失挂载前缀：{playlist}"
    );
    audio(
        f.client
            .get(format!("{}{expected}", f.base))
            .bearer_auth(&shared.token),
        mp3,
        StatusCode::OK,
        "audio/mpeg",
        MP3_ETAG,
        false,
    )
    .await?;
    audio(
        f.fnmusic(Method::GET, "/fnmusic", "/download/track", &shared.token)
            .query(&[("guid", guid)]),
        mp3,
        StatusCode::OK,
        "audio/mpeg",
        MP3_ETAG,
        true,
    )
    .await?;
    for validator in [None, Some(MP3_ETAG)] {
        let mut request = f
            .fnmusic(Method::GET, "", "/download/track", &shared.token)
            .query(&[("guid", guid)])
            .header(header::RANGE, "bytes=10-");
        if let Some(validator) = validator {
            request = request.header(header::IF_RANGE, validator);
        }
        audio(
            request,
            &mp3[10..],
            StatusCode::PARTIAL_CONTENT,
            "audio/mpeg",
            MP3_ETAG,
            true,
        )
        .await?;
    }
    let stale = f
        .fnmusic(Method::GET, "/fnmusic", "/download/track", &shared.token)
        .query(&[("guid", guid)])
        .header(header::RANGE, "bytes=10-")
        .header(header::IF_RANGE, "\"different-file\"")
        .send()
        .await?;
    ensure!(
        stale.status() == StatusCode::RANGE_NOT_SATISFIABLE
            && stale.headers()[header::CONTENT_LENGTH] == "0"
            && stale.bytes().await?.is_empty(),
        "飞牛接受了不匹配的 If-Range，或把错误信封交给了下载器"
    );
    audio(
        f.web(Method::GET, "/stream/tr-wy-101?quality=flac&delivery=proxy"),
        flac,
        StatusCode::OK,
        "audio/flac",
        FLAC_ETAG,
        false,
    )
    .await?;
    f.web_json(
        Method::PUT,
        "/settings",
        Some(json!({"streamMode":"redirect"})),
    )
    .await?;
    let direct = f
        .web(Method::GET, "/stream/tr-wy-101?quality=320k&record=false")
        .send()
        .await?;
    ensure!(
        direct.status() == StatusCode::FOUND
            && direct.headers()[header::LOCATION]
                .to_str()?
                .starts_with(&offline.state.base)
            && direct.bytes().await?.is_empty(),
        "未要求安全代理时没有交出已探测的真实直链"
    );
    audio(
        f.web(Method::GET, "/stream/tr-wy-101?quality=320k&secure=1"),
        mp3,
        StatusCode::OK,
        "audio/mpeg",
        MP3_ETAG,
        false,
    )
    .await?;
    // 同一官方音源的无此音质、伪音频、跨平台失败和全 normal 失败分别进入不同回落路径。
    for id in ["tr-wy-103", "tr-wy-102"] {
        audio(
            f.web(
                Method::GET,
                &format!("/stream/{id}?quality=flac&delivery=proxy"),
            ),
            mp3,
            StatusCode::OK,
            "audio/mpeg",
            MP3_ETAG,
            false,
        )
        .await?;
    }
    for id in ["tr-wy-105", "tr-wy-104"] {
        f.web_json(
            Method::POST,
            &format!("/sources/instances/{normal}/reset-schedule"),
            Some(json!({})),
        )
        .await?;
        audio(
            f.web(
                Method::GET,
                &format!("/stream/{id}?quality=320k&delivery=proxy"),
            ),
            mp3,
            StatusCode::OK,
            "audio/mpeg",
            MP3_ETAG,
            false,
        )
        .await?;
    }
    let fallback_state = f
        .web_json(Method::GET, &format!("/sources/instances/{fallback}"), None)
        .await?;
    ensure!(
        fallback_state["schedule"] == json!([]),
        "ChKSz 兜底被错误纳入 normal 调度评分"
    );
    let statistics = f
        .web_json(
            Method::GET,
            &format!("/sources/instances/{normal}/statistics"),
            None,
        )
        .await?;
    ensure!(
        statistics["summary"]["success"].as_u64().unwrap_or(0) > 0
            && statistics["summary"]["failed"].as_u64().unwrap_or(0) > 0
            && !statistics.to_string().contains("http://"),
        "真实洛雪调用统计没有成功失败事实或泄漏直链"
    );
    let statistics = f
        .web_json(
            Method::GET,
            &format!("/sources/instances/{fallback}/statistics"),
            None,
        )
        .await?;
    ensure!(
        statistics["summary"]["success"] == 1
            && statistics["summary"]["calls"] == 1
            && !statistics.to_string().contains(API_KEY),
        "真实兜底调用没有准确计入统计"
    );
    let captured = offline.state.requests.lock().unwrap();
    ensure!(
        captured
            .iter()
            .any(|request| request.path.starts_with("/audio/bad/wy/102")
                && request.headers[header::RANGE] == "bytes=0-262143"),
        "伪音频没有进入真实宿主前缀探测"
    );
    ensure!(
        !captured
            .iter()
            .any(|request| request.path.starts_with("/audio/bad/")
                && !request.headers.contains_key(header::RANGE)),
        "伪音频被当作正常音频交付"
    );
    ensure!(
        captured
            .iter()
            .any(|request| request.path.starts_with("/audio/mp3/")
                && request
                    .headers
                    .get(header::IF_RANGE)
                    .is_some_and(|value| value == MP3_ETAG)),
        "真实断点续传校验器没有到达本地上游"
    );
    Ok(())
}

async fn reports_and_stats(f: &Fixture, shared: &Shared) -> Result<()> {
    let stats = f.web_json(Method::GET, "/stats?range=all", None).await?;
    ensure!(
        stats["plays"] == 0
            && stats["clientMs"] == 0
            && stats["webMs"] == 0
            && f.web_json(Method::GET, "/stats/history", None).await?["total"] == 0
            && f.web_json(Method::GET, "/stats/now-playing", None).await?["total"] == 0,
        "实际音频交付伪造了听歌上报"
    );
    f.subsonic_json(
        "",
        "scrobble.view",
        &[("id", "tr-wy-101"), ("submission", "false")],
    )
    .await?;
    let playing = f.web_json(Method::GET, "/stats/now-playing", None).await?;
    ensure!(
        playing["total"] == 1
            && playing["items"][0]["trackId"] == "tr-wy-101"
            && playing["items"][0]["userName"] == "admin"
            && playing["items"][0]["client"] == "联合 Subsonic 客户端",
        "Subsonic started 没有正确记录正在播放"
    );
    ensure!(
        f.web_json(Method::GET, "/stats?range=all", None).await?["plays"] == 0,
        "submission=false 被误算为听歌次数"
    );
    let sub_at = (now_ms() - 120000).to_string();
    for _ in 0..2 {
        f.subsonic_json(
            "/subsonic",
            "scrobble.view",
            &[
                ("id", "tr-wy-101"),
                ("submission", "true"),
                ("time", &sub_at),
                ("session", "full-stack-subsonic-session"),
            ],
        )
        .await?;
    }
    let fn_at = now_ms() - 100000;
    let event = json!({"sessionKey":"full-stack-fnmusic-session","durationMs":3000,"playedAt":fn_at,"events":[{"eventType":"track_play","payload":{"trackGUID":shared.guids["tr-wy-103"]}}]});
    for _ in 0..2 {
        fnmusic_json(
            f.fnmusic(Method::POST, "", "/event/report", &shared.token)
                .json(&event),
        )
        .await?;
    }
    let stats = f.web_json(Method::GET, "/stats?range=all", None).await?;
    ensure!(
        stats["plays"] == 2
            && stats["clientMs"] == 5000
            && stats["webMs"] == 0
            && stats["unknownDuration"] == 0,
        "两协议共享统计或会话防重失败：{stats}"
    );
    let web_at = now_ms() - 80000;
    f.web_json(
        Method::POST,
        "/stats/report",
        Some(json!({"trackId":"tr-wy-102","event":"started","client":"网页联合播放器"})),
    )
    .await?;
    for _ in 0..2 {
        f.web_json(Method::POST,"/stats/report",Some(json!({"trackId":"tr-wy-102","event":"played","client":"网页联合播放器","sessionKey":"full-stack-web-session","playedAt":web_at,"durationMs":1000}))).await?;
    }
    let stats = f.web_json(Method::GET, "/stats?range=all", None).await?;
    ensure!(
        stats["plays"] == 3
            && stats["tracks"] == 3
            && stats["clientMs"] == 5000
            && stats["webMs"] == 1000
            && stats["totalMs"] == 6000
            && no_private(&stats),
        "网页和客户端来源没有准确分开或泄漏平台数据：{stats}"
    );
    let history = f
        .web_json(Method::GET, "/stats/history?limit=10", None)
        .await?;
    ensure!(
        history["total"] == 3
            && history["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["track"]["id"].as_str().unwrap())
                .collect::<Vec<_>>()
                == ["tr-wy-102", "tr-wy-103", "tr-wy-101"]
            && history["items"][0]["playedAt"] == web_at
            && history["items"][1]["playedAt"] == fn_at
            && history["items"][2]["playedAt"] == sub_at.parse::<i64>()?
            && no_private(&history),
        "跨协议历史顺序、毫秒起点或防重不一致"
    );
    let playing = f.web_json(Method::GET, "/stats/now-playing", None).await?;
    let actual: HashSet<_> = playing["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            (
                item["trackId"].as_str().unwrap(),
                item["client"].as_str().unwrap(),
            )
        })
        .collect();
    ensure!(
        playing["total"] == 3
            && actual
                == HashSet::from([
                    ("tr-wy-101", "联合 Subsonic 客户端"),
                    ("tr-wy-103", "飞牛音乐"),
                    ("tr-wy-102", "网页联合播放器")
                ]),
        "正在播放没有同时反映三个真实客户端"
    );
    let sub_playing = f
        .subsonic_json("/subsonic", "getNowPlaying.view", &[])
        .await?;
    ensure!(
        sub_playing["nowPlaying"]["entry"]
            .as_array()
            .context("Subsonic 没有正在播放数组")?
            .len()
            == 3,
        "Subsonic 没有读到飞牛和网页的正在播放"
    );
    let fn_history =
        fnmusic_json(f.fnmusic(Method::GET, "/fnmusic", "/play-history/list", &shared.token))
            .await?;
    ensure!(
        fn_history["total"] == 3 && fn_history["list"][0]["guid"] == shared.guids["tr-wy-102"],
        "飞牛没有立即读到网页与 Subsonic 的共享历史"
    );
    Ok(())
}

fn stage_position(
    events: &[Value],
    stage: &str,
    quality: &str,
    error: Option<&str>,
) -> Result<usize> {
    events
        .iter()
        .position(|event| {
            event["stage"] == stage
                && event["quality"] == quality
                && event["error"].as_str() == error
        })
        .with_context(|| format!("缺少阶段 {stage}/{quality}/{error:?}：{events:?}"))
}

async fn diagnostics(f: &Fixture, normal: &str, fallback: &str) -> Result<()> {
    let logs = timeout(WAIT, async {
        loop {
            let logs = f
                .web_json(Method::GET, "/playback/logs?limit=100", None)
                .await?;
            if logs["total"] == 10
                && logs["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|log| log["outcome"] == "success")
            {
                return Ok::<_, anyhow::Error>(logs);
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .context("真实音频交付诊断未完整收尾")??;
    let items = logs["items"].as_array().context("播放诊断没有日志数组")?;
    let mut protocols = BTreeMap::new();
    let mut saw_fresh_probe = false;
    let mut saw_cached_probe = false;
    for log in items {
        let id = log["id"].as_i64().context("日志没有 ID")?;
        ensure!(
            log["userId"] == 1
                && log["delivery"] == "proxy"
                && [json!("200"), json!("206")].contains(&log["status"])
                && log["updatedAt"].as_i64() >= log["startedAt"].as_i64(),
            "诊断身份、交付结果或时序不正确：{log}"
        );
        *protocols
            .entry(log["pluginId"].as_str().unwrap_or("web").to_owned())
            .or_insert(0) += 1;
        let detail = f
            .web_json(Method::GET, &format!("/playback/logs/{id}"), None)
            .await?;
        let response = f
            .web_json(Method::GET, &format!("/playback/logs/{id}/events"), None)
            .await?;
        ensure!(
            detail["log"] == *log && detail["events"] == response["items"],
            "诊断详情和独立 events 端点不一致"
        );
        let events = response["items"].as_array().context("诊断没有阶段事件")?;
        // prepare 是准备失败或取消的收尾事件；本轮成功交付按实际探测与复制阶段断言。
        for stage in ["metadata", "media_probe", "proxy_response", "proxy_copy"] {
            ensure!(
                events.iter().any(|event| event["stage"] == stage),
                "日志 {id} 缺少 {stage} 阶段：{events:?}"
            );
        }
        let final_event = events
            .iter()
            .find(|event| event["stage"] == "proxy_copy")
            .unwrap();
        ensure!(
            final_event["error"].is_null() && final_event["status"] == log["status"],
            "诊断最终交付状态与真实 HTTP 不一致"
        );
        saw_fresh_probe |= events
            .iter()
            .any(|event| event["stage"] == "media_probe_start");
        saw_cached_probe |= log["cached"] == true;
        ensure!(
            events
                .windows(2)
                .all(|window| window[0]["at"].as_i64() <= window[1]["at"].as_i64())
                && events
                    .iter()
                    .all(|event| event["at"].as_i64() >= log["startedAt"].as_i64()),
            "诊断阶段时间顺序不合法"
        );
        match log["trackId"].as_str().unwrap() {
            "tr-wy-102" => {
                ensure!(
                    log["requestedQuality"] == "flac"
                        && log["quality"] == "320k"
                        && log["instanceId"] == normal,
                    "伪音频失败后没有在真实洛雪源降档"
                );
                ensure!(
                    stage_position(events, "media_probe", "flac", Some("invalid_audio"))?
                        < stage_position(events, "media_probe", "320k", None)?,
                    "伪音频没有经真实 FFmpeg 拒绝后降档"
                );
            }
            "tr-wy-103" => {
                ensure!(
                    log["requestedQuality"] == "flac"
                        && log["quality"] == "320k"
                        && log["instanceId"] == normal,
                    "无此音质后没有准确记录降档"
                );
                ensure!(
                    stage_position(events, "music_url", "flac", Some("no_quality"))?
                        < stage_position(events, "media_probe", "320k", None)?,
                    "无此音质错误没有先于合法音频探测"
                );
            }
            "tr-wy-105" => {
                ensure!(
                    log["resolvedTrackId"] != "tr-wy-105"
                        && log["instanceId"] == normal
                        && events.iter().any(|event| event["stage"] == "cross_search"),
                    "真实 musicSdk 没有完成同曲跨平台回落"
                );
            }
            "tr-wy-104" => {
                ensure!(
                    log["instanceId"] == fallback
                        && log["resolvedTrackId"] == "tr-wy-104"
                        && log["quality"] == "320k",
                    "最终兜底没有记录真实 ChKSz 身份"
                );
                let fallback_at = events
                    .iter()
                    .position(|event| {
                        event["stage"] == "fallback" && event["instanceId"] == fallback
                    })
                    .context("兜底缺少阶段事件")?;
                ensure!(
                    events[..fallback_at]
                        .iter()
                        .any(|event| event["stage"] == "music_url"
                            && event["instanceId"] == normal
                            && event["error"] == "not_found"),
                    "普通源未确定失败就提前进入兜底"
                );
                ensure!(
                    events[fallback_at..]
                        .iter()
                        .any(|event| event["stage"] == "media_probe"
                            && event["instanceId"] == fallback
                            && event["error"].is_null()),
                    "ChKSz 音频未经过真实探测"
                );
            }
            "tr-wy-101" => ensure!(
                log["instanceId"] == normal && log["resolvedTrackId"] == "tr-wy-101",
                "普通播放没有记录真实洛雪来源"
            ),
            other => anyhow::bail!("诊断混入非本轮实际播放曲目 {other}"),
        }
        let safe = serde_json::to_string(&detail)?;
        ensure!(
            !safe.contains(API_KEY)
                && !safe.contains(PASSWORD)
                && !safe.contains("http://")
                && !safe.contains("apikey="),
            "播放诊断泄漏凭据或签名直链"
        );
    }
    ensure!(
        protocols
            == BTreeMap::from([
                ("subsonic".into(), 2),
                ("fnmusic".into(), 2),
                ("web".into(), 6)
            ]),
        "三种入口的真实播放诊断数量不准确：{protocols:?}"
    );
    ensure!(
        saw_fresh_probe && saw_cached_probe,
        "诊断没有区分真实探测与已验证资源缓存"
    );
    let range_logs = items.iter().filter(|log| log["status"] == "206").count();
    ensure!(range_logs == 1, "Range 播放的真实 206 结果没有准确记录");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn 五官方插件共同完成网页双协议资料库封面音频调度统计与诊断闭环() -> Result<()> {
    let offline = Offline::start().await?;
    let f = Fixture::start(&offline).await?;
    let result: Result<()> = async {
        let original = mounts_and_install(&f).await.context("挂载与热安装阶段")?;
        let (normal, fallback) = configure_sources(&f, &original)
            .await
            .context("真实音源配置阶段")?;
        let shared = metadata_library_cover(&f)
            .await
            .context("跨协议元数据、资料库与封面阶段")?;
        media_loop(&f, &shared, &offline, &normal, &fallback)
            .await
            .context("音频交付与调度阶段")?;
        reports_and_stats(&f, &shared)
            .await
            .context("跨客户端播放统计阶段")?;
        diagnostics(&f, &normal, &fallback)
            .await
            .context("真实播放诊断阶段")?;
        // 完整闭环结束后仍使用同一宿主、同一歌单与五个独立 Ready 进程。
        ensure!(
            format!("http://{}", f.host.local_addr()) == f.base,
            "联合联调重启过宿主"
        );
        ready(&f.host, &PLUGINS).await?;
        let playlist = f
            .web_json(
                Method::GET,
                &format!("/library/playlists/{}", shared.playlist_id),
                None,
            )
            .await?;
        ensure!(
            playlist["playlist"]["trackCount"] == 25
                && fnmusic_json(
                    f.fnmusic(Method::GET, "", "/playlist/detail", &shared.token)
                        .query(&[("guid", &shared.playlist_guid)])
                )
                .await?["trackCount"]
                    == 25,
            "完整播放联调改变了共享资料库"
        );
        offline.assert_offline()?;
        let db = Db::open(f.directory.path()).await?;
        let encrypted: String = db
            .main_read(|tx| {
                Ok(tx.query_row(
                    "SELECT fields FROM source_instances WHERE plugin_id='chksz'",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await?;
        ensure!(!encrypted.contains(API_KEY), "兜底密钥没有加密落库");
        Ok(())
    }
    .await;
    let pids: Vec<_> = f
        .host
        .supervisor()
        .list()
        .iter()
        .filter_map(|status| status.pid)
        .collect();
    let stopped = f.host.shutdown().await;
    result?;
    stopped?;
    for pid in pids {
        ensure!(
            !Path::new(&format!("/proc/{pid}")).exists(),
            "退出没有回收官方插件进程 {pid}"
        );
    }
    Ok(())
}
