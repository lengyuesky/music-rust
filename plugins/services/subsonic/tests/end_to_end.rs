#![cfg(target_os = "linux")]
//! 真实宿主与真实服务/平台/音源进程的端到端测试，完整覆盖 8.1–8.8；上游全部在本地。

use std::{
    fs,
    io::Cursor,
    os::unix::fs::PermissionsExt as _,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context as _, Result, ensure};
use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::HeaderMap,
    response::Response,
    routing::get,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use image::{DynamicImage, ImageFormat};
use lxsc_host::{
    Host,
    config::Config,
    db::{Db, now_ms},
    plugins::supervisor::PluginState,
};
use lxsc_proto::{LINUX_AMD64, LINUX_ARM64, Manifest};
use md5::{Digest as _, Md5};
use reqwest::{Client, Method, RequestBuilder, StatusCode, header};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    net::TcpListener,
    process::Command,
    sync::Notify,
    task::JoinHandle,
    time::{sleep, timeout},
};

const PASSWORD: &str = "subsonic-端到端-123456";
const PLATFORM: &str = "subsonic-test-platform";
const SOURCE: &str = "subsonic-test-source";
const LISTENER_PASSWORD: &str = "listener-密码-123456";
const PLATFORM_MANIFEST: &str = r#"{
  "id":"subsonic-test-platform","name":"Subsonic 本地测试平台","version":"__CARGO_PKG_VERSION__","kind":"platform","protocol":1,
  "description":"固定本地元数据，不访问公网",
  "entry":{"linux-amd64":"bin/linux-amd64/subsonic-test-platform","linux-arm64":"bin/linux-arm64/subsonic-test-platform"},
  "settings":[],"platform":{"platforms":[{"id":"sx","name":"本地测试","capabilities":["search.tracks","search.artists","search.albums","track","artist","artist.albums","album","boards","lyric"]}]}
}"#;
const SOURCE_MANIFEST: &str = r#"{
  "id":"subsonic-test-source","name":"Subsonic 本地测试音源","version":"__CARGO_PKG_VERSION__","kind":"source","protocol":1,
  "description":"返回本地测试服务器的音频地址",
  "entry":{"linux-amd64":"bin/linux-amd64/subsonic-test-platform","linux-arm64":"bin/linux-arm64/subsonic-test-platform"},
  "settings":[],"source":{"role":"normal","instances":"multiple","instance":{"payload":null,"fields":[{"key":"url","label":"本地音频地址","type":"string","required":true}]}}
}"#;

fn stage(directory: &Path, raw: &str, binary: &str) -> Result<()> {
    let manifest: Manifest =
        serde_json::from_str(&raw.replace("__CARGO_PKG_VERSION__", env!("CARGO_PKG_VERSION")))?;
    manifest.validate()?;
    let target = if cfg!(target_arch = "aarch64") {
        LINUX_ARM64
    } else {
        LINUX_AMD64
    };
    let root = directory
        .join("plugins")
        .join(manifest.kind.directory())
        .join(&manifest.id);
    let executable = root.join(&manifest.entry[target]);
    fs::create_dir_all(executable.parent().context("测试插件入口缺少目录")?)?;
    fs::copy(binary, &executable)?;
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755))?;
    fs::write(root.join("plugin.json"), serde_json::to_vec(&manifest)?)?;
    Ok(())
}

fn client() -> Result<Client> {
    Ok(Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()?)
}

async fn ready(host: &Host, plugins: &[&str]) -> Result<()> {
    timeout(Duration::from_secs(15), async {
        loop {
            if plugins.iter().all(|id| {
                host.supervisor()
                    .status(id)
                    .is_some_and(|state| state.state == PluginState::Ready && state.pid.is_some())
            }) {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .context("真实插件未完成自动发现、握手和就绪")?;
    Ok(())
}

async fn start(directory: &Path, first: bool) -> Result<Host> {
    let host = Host::start(Config {
        listen: "127.0.0.1:0".into(),
        data_dir: directory.into(),
        admin_password: if first {
            PASSWORD.into()
        } else {
            String::new()
        },
        ..Config::default()
    })
    .await?;
    if let Err(error) = ready(&host, &["subsonic", PLATFORM]).await {
        host.shutdown().await?;
        return Err(error);
    }
    Ok(host)
}

async fn fixture_directory() -> Result<TempDir> {
    let directory = tempfile::Builder::new()
        .prefix("sub-e2e-")
        .tempdir_in("/tmp")?;
    stage(
        directory.path(),
        include_str!("../plugin.json"),
        env!("CARGO_BIN_EXE_lxsc-plugin-subsonic"),
    )?;
    stage(
        directory.path(),
        PLATFORM_MANIFEST,
        env!("CARGO_BIN_EXE_subsonic-test-platform"),
    )?;
    let db = Db::open(directory.path()).await?;
    for (key, value) in [
        ("searchSources", "[\"sx\"]"),
        ("showBoards", "false"),
        ("customLyricsURL", "\"\""),
        ("customCoverURL", "\"\""),
        ("coverMode", "\"proxy\""),
    ] {
        db.set_setting(key, value).await?;
    }
    drop(db);
    Ok(directory)
}

async fn fixture() -> Result<(TempDir, Host, Client)> {
    let directory = fixture_directory().await?;
    let host = start(directory.path(), true).await?;
    Ok((directory, host, client()?))
}

fn base(host: &Host) -> String {
    format!("http://{}", host.local_addr())
}

fn request(
    client: &Client,
    base: &str,
    method: Method,
    mount: &str,
    endpoint: &str,
    pairs: &[(&str, &str)],
) -> RequestBuilder {
    let mut query = vec![("u", "admin"), ("p", PASSWORD), ("f", "json")];
    if !pairs.iter().any(|(key, _)| *key == "c") {
        query.push(("c", "Symfonium"));
    }
    query.extend_from_slice(pairs);
    client
        .request(method, format!("{base}{mount}/rest/{endpoint}"))
        .query(&query)
}

async fn success(request: RequestBuilder) -> Result<Value> {
    let response = request.send().await?;
    let status = response.status();
    let text = response.text().await?;
    ensure!(
        status == StatusCode::OK,
        "Subsonic 请求 HTTP {status}：{text}"
    );
    let value: Value = serde_json::from_str(&text)?;
    let root = value["subsonic-response"].clone();
    ensure!(root["status"] == "ok", "Subsonic 返回协议错误：{text}");
    Ok(root)
}

async fn failure(request: RequestBuilder, status: StatusCode, code: u16) -> Result<()> {
    let response = request.send().await?;
    let actual = response.status();
    let text = response.text().await?;
    ensure!(
        actual == status,
        "预期 HTTP {status}，实际 {actual}：{text}"
    );
    let value: Value = serde_json::from_str(&text)?;
    ensure!(
        value["subsonic-response"]["status"] == "failed"
            && value["subsonic-response"]["error"]["code"] == code,
        "预期错误码 {code}：{text}"
    );
    Ok(())
}

async fn call(
    client: &Client,
    base: &str,
    endpoint: &str,
    pairs: &[(&str, &str)],
) -> Result<Value> {
    success(request(client, base, Method::GET, "", endpoint, pairs)).await
}

async fn web(
    client: &Client,
    base: &str,
    cookie: &str,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> Result<Value> {
    let mut request = client
        .request(method, format!("{base}/web/api{path}"))
        .header("origin", base)
        .header(header::COOKIE, cookie);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await?;
    let status = response.status();
    let text = response.text().await?;
    ensure!(
        status.is_success(),
        "真实宿主网页接口 {path} HTTP {status}：{text}"
    );
    Ok(serde_json::from_str(&text)?)
}

async fn cookie(client: &Client, base: &str) -> Result<String> {
    let response = client
        .post(format!("{base}/web/api/auth/login"))
        .header("origin", base)
        .json(&json!({"username":"admin","password":PASSWORD}))
        .send()
        .await?;
    ensure!(response.status() == StatusCode::OK, "真实网页登录失败");
    Ok(response
        .headers()
        .get(header::SET_COOKIE)
        .context("没有会话 Cookie")?
        .to_str()?
        .split(';')
        .next()
        .context("Cookie 为空")?
        .to_owned())
}

async fn api_key(client: &Client, base: &str, cookie: &str) -> Result<String> {
    let response = client
        .post(format!("{base}/web/api/users/me/api-keys"))
        .header("origin", base)
        .header(header::COOKIE, cookie)
        .json(&json!({"label":"本地端到端客户端","days":0}))
        .send()
        .await?;
    ensure!(
        response.status() == StatusCode::CREATED,
        "真实 API 密钥创建失败"
    );
    let value: Value = response.json().await?;
    Ok(value["apiKey"]
        .as_str()
        .context("真实宿主没有返回新密钥")?
        .into())
}

const AUDIO_ETAG: &str = "\"subsonic-local-audio-v1\"";

#[derive(Default)]
struct ProbeGate {
    started: Notify,
    release: Notify,
}

#[derive(Clone)]
struct AudioState {
    bytes: Arc<Vec<u8>>,
    requests: Arc<Mutex<Vec<HeaderMap>>>,
    first_probe: Option<Arc<ProbeGate>>,
    reject_player: Arc<AtomicBool>,
}

struct LocalAudio {
    url: String,
    state: AudioState,
    task: JoinHandle<()>,
}

impl Drop for LocalAudio {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve_audio(State(state): State<AudioState>, request: Request) -> Response {
    let first = {
        let mut requests = state.requests.lock().unwrap();
        requests.push(request.headers().clone());
        requests.len() == 1
    };
    if first && let Some(gate) = state.first_probe {
        gate.started.notify_one();
        gate.release.notified().await;
    }
    if state.reject_player.load(Ordering::Relaxed)
        && request.headers().contains_key("x-test-player")
    {
        return Response::builder()
            .status(StatusCode::FORBIDDEN)
            .body(Body::empty())
            .unwrap();
    }
    let total = state.bytes.len();
    let mut start = 0;
    let mut end = total - 1;
    let mut status = StatusCode::OK;
    let range = request
        .headers()
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok());
    let matches = request
        .headers()
        .get(header::IF_RANGE)
        .is_none_or(|value| value == AUDIO_ETAG);
    if let Some(range) = range.filter(|_| matches) {
        let span = range
            .strip_prefix("bytes=")
            .and_then(|range| range.split_once('-'))
            .and_then(|(first, last)| {
                if first.is_empty() {
                    let count = last.parse::<usize>().ok().filter(|count| *count > 0)?;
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
        let Some(span) = span else {
            return Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{total}"))
                .body(Body::empty())
                .unwrap();
        };
        (start, end) = span;
        status = StatusCode::PARTIAL_CONTENT;
    }
    let mut response = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "audio/mpeg")
        .header(header::CONTENT_LENGTH, (end - start + 1).to_string())
        .header(header::ETAG, AUDIO_ETAG)
        .header(header::ACCEPT_RANGES, "bytes");
    if status == StatusCode::PARTIAL_CONTENT {
        response = response.header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{total}"),
        );
    }
    response
        .body(if request.method() == Method::HEAD {
            Body::empty()
        } else {
            Body::from(state.bytes[start..=end].to_vec())
        })
        .unwrap()
}

async fn local_audio(first_probe: Option<Arc<ProbeGate>>) -> Result<LocalAudio> {
    // 容器已有 ffmpeg；只生成离线音频，不安装本机工具链或访问外部服务。
    let mut command = Command::new("ffmpeg");
    command.kill_on_drop(true).args([
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=44100",
        "-t",
        "12.345",
        "-c:a",
        "libmp3lame",
        "-b:a",
        "320k",
        "-threads",
        "1",
        "-f",
        "mp3",
        "pipe:1",
    ]);
    let generated = timeout(Duration::from_secs(30), command.output())
        .await
        .context("离线 MP3 生成超时")??;
    ensure!(
        generated.status.success() && !generated.stdout.is_empty(),
        "离线 MP3 生成失败：{}",
        String::from_utf8_lossy(&generated.stderr)
    );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/audio", listener.local_addr()?);
    let state = AudioState {
        bytes: Arc::new(generated.stdout),
        requests: Arc::new(Mutex::new(Vec::new())),
        first_probe,
        reject_player: Arc::default(),
    };
    let app = Router::new()
        .route("/audio", get(serve_audio))
        .with_state(state.clone());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Ok(LocalAudio { url, state, task })
}

async fn playback_logs(db: &Db) -> Result<i64> {
    db.main_read(|connection| {
        Ok(connection.query_row("SELECT count(*) FROM playback_logs", [], |row| row.get(0))?)
    })
    .await
}

#[tokio::test]
async fn 真实宿主自动发现握手两处挂载与四种认证均可用() -> Result<()> {
    let (_directory, host, client) = fixture().await?;
    let result = async {
        let base = base(&host);
        for route in ["/rest/ping.view", "/subsonic/rest/ping.view"] {
            let response = client.get(format!("{base}{route}")).send().await?;
            ensure!(
                response.status() == StatusCode::OK,
                "根路径或路径段挂载不可用"
            );
            let xml = response.text().await?;
            let document = roxmltree::Document::parse(&xml)?;
            ensure!(
                document.root_element().attribute("status") == Some("ok"),
                "无认证 ping 不兼容"
            );
            ensure!(
                document.root_element().attribute("openSubsonic") == Some("true"),
                "未声明 OpenSubsonic"
            );
        }
        let cookie = cookie(&client, &base).await?;
        let api_key = api_key(&client, &base, &cookie).await?;
        let encoded = format!("enc:{}", hex::encode(PASSWORD.as_bytes()));
        let token = hex::encode(Md5::digest(format!("{PASSWORD}fixture-salt").as_bytes()))
            .to_ascii_uppercase();
        for mut credentials in [
            vec![("u", "admin"), ("p", PASSWORD)],
            vec![("u", "admin"), ("p", encoded.as_str())],
            vec![("u", "admin"), ("t", token.as_str()), ("s", "fixture-salt")],
            vec![("apiKey", api_key.as_str())],
        ] {
            credentials.extend([("f", "json"), ("c", "Feishin")]);
            for mount in ["", "/subsonic"] {
                let response = client
                    .get(format!("{base}{mount}/rest/getUser.view"))
                    .header("x-lxsc-request-id", "forged-request-id")
                    .query(&credentials)
                    .send()
                    .await?;
                ensure!(
                    response
                        .headers()
                        .get("x-request-id")
                        .is_some_and(|id| id != "forged-request-id"),
                    "宿主没有替换伪造请求标识"
                );
                let value: Value = response.json().await?;
                ensure!(
                    value["subsonic-response"]["status"] == "ok",
                    "真实认证方式失败：{value}"
                );
                ensure!(
                    value["subsonic-response"]["user"]["username"] == "admin",
                    "认证用户不正确"
                );
            }
        }
        let wrong: Value = client
            .get(format!("{base}/rest/ping.view"))
            .query(&[("u", "admin"), ("p", "wrong"), ("f", "json")])
            .send()
            .await?
            .json()
            .await?;
        ensure!(
            wrong["subsonic-response"]["error"]["code"] == 40,
            "错误口令没有拒绝"
        );
        let response = client
            .post(format!("{base}/rest/ping"))
            .form(&[("u", "admin"), ("p", PASSWORD), ("f", "json")])
            .send()
            .await?;
        let value: Value = response.json().await?;
        ensure!(
            value["subsonic-response"]["status"] == "ok",
            "真实 formPost 不可用"
        );
        let token_info: Value = client
            .get(format!("{base}/rest/tokenInfo.view"))
            .query(&[("apiKey", api_key.as_str()), ("f", "json")])
            .send()
            .await?
            .json()
            .await?;
        ensure!(
            token_info["subsonic-response"]["tokenInfo"]["username"] == "admin",
            "tokenInfo 未识别 API 密钥用户"
        );
        Result::<()>::Ok(())
    }
    .await;
    host.shutdown().await?;
    result
}

#[tokio::test]
async fn 真实宿主_local搜索成功并跨一千首分页返回资料库曲目() -> Result<()> {
    let (directory, host, client) = fixture().await?;
    let result = async {
        let db = Db::open(directory.path()).await?;
        let tracks = (0..1_005)
            .map(|index| {
                serde_json::from_value(json!({
                    "id":format!("tr-sx-local-{index:04}"), "platform":"sx", "key":format!("local-{index:04}"),
                    "name":format!("回归本地曲目{index:04}"), "artists":[{"name":"回归歌手"}],
                    "album":null, "durationMs":1_000, "cover":null, "qualities":["320k"],
                    "extra":null
                }))
            })
            .collect::<std::result::Result<Vec<lxsc_proto::Track>, _>>()?;
        db.upsert_tracks(tracks).await?;
        let base = base(&host);
        for mount in ["", "/subsonic"] {
            let root = success(request(
                &client,
                &base,
                Method::GET,
                mount,
                "search3.view",
                &[
                    ("query", "local:回归本地曲目"),
                    ("songCount", "1"),
                    ("artistCount", "0"),
                    ("albumCount", "0"),
                ],
            ))
            .await?;
            ensure!(
                root["searchResult3"]["song"][0]["id"] == "tr-sx-local-0000",
                "local 搜索没有返回真实资料库曲目：{root}"
            );
            let root = success(request(
                &client,
                &base,
                Method::GET,
                mount,
                "search3.view",
                &[
                    ("query", "local:回归本地曲目"),
                    ("songOffset", "1000"),
                    ("songCount", "5"),
                    ("artistCount", "0"),
                    ("albumCount", "0"),
                ],
            ))
            .await?;
            let songs = root["searchResult3"]["song"]
                .as_array()
                .context("local 搜索结果不是歌曲数组")?;
            ensure!(
                songs.len() == 5
                    && songs[0]["id"] == "tr-sx-local-1000"
                    && songs[4]["id"] == "tr-sx-local-1004",
                "合法分页丢失了一千首之后的曲目：{root}"
            );
        }
        Ok(())
    }
    .await;
    host.shutdown().await?;
    result
}

#[tokio::test]
async fn 真实宿主用户权限元数据搜索与封面接管输出图片字节() -> Result<()> {
    let (_directory, host, client) = fixture().await?;
    let result = async {
        let base = base(&host);
        let cookie = cookie(&client, &base).await?;
        let response = client.post(format!("{base}/web/api/users")).header("origin", &base).header(header::COOKIE, &cookie).json(&json!({"name":"listener","password":"listener-密码-123456","isAdmin":false,"quality":"320k"})).send().await?;
        ensure!(response.status() == StatusCode::CREATED, "真实普通用户创建失败");
        let users = call(&client, &base, "getUsers", &[]).await?;
        ensure!(users["users"]["user"].as_array().context("用户列表不是数组")?.len() == 2, "真实管理员无法列出全部用户");
        let user = call(&client, &base, "getUser", &[("username","listener")]).await?;
        ensure!(user["user"]["adminRole"] == false, "普通用户角色错误");
        for endpoint in ["getUser", "getUsers"] {
            let value: Value = client.get(format!("{base}/rest/{endpoint}")).query(&[("u","listener"),("p","listener-密码-123456"),("f","json"),("username","admin")]).send().await?.json().await?;
            ensure!(value["subsonic-response"]["error"]["code"] == 50, "普通用户越权读取了用户资料");
        }
        let search = call(&client, &base, "search3.view", &[("query","本地测试"),("songCount","1"),("artistCount","1"),("albumCount","1")]).await?;
        let result = &search["searchResult3"];
        ensure!(result["song"][0]["id"] == "tr-sx-sample", "真实宿主 8.3 搜索未返回曲目");
        ensure!(result["song"][0]["duration"] == 12, "时长未按整数秒转换");
        ensure!(result["artist"][0]["id"].as_str().context("歌手缺少 ID")?.len() == 46, "歌手 ID 长度不稳定");
        ensure!(result["album"][0]["id"].as_str().context("专辑缺少 ID")?.len() == 46, "专辑 ID 长度不稳定");
        let response = client.get(format!("{base}/rest/getCoverArt.view")).query(&[("u","admin"),("p",PASSWORD),("id","tr-sx-sample"),("size","32")]).send().await?;
        ensure!(response.status() == StatusCode::OK, "真实封面交付未成功");
        ensure!(response.headers().get(header::CONTENT_TYPE).context("封面没有类型")? == "image/png", "宿主没有接管输出占位图片");
        ensure!(!response.headers().keys().any(|name| name.as_str().starts_with("x-lxsc-")), "交付指令泄露到客户端");
        let bytes = response.bytes().await?;
        ensure!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"), "返回的不是封面图片字节");
        let response = client.head(format!("{base}/subsonic/rest/getCoverArt.view")).query(&[("u","admin"),("p",PASSWORD),("id","tr-sx-sample")]).send().await?;
        ensure!(response.status() == StatusCode::OK && response.bytes().await?.is_empty(), "宿主封面 HEAD 没有保持空正文");
        Result::<()>::Ok(())
    }.await;
    host.shutdown().await?;
    result
}

fn listener_request(
    client: &Client,
    base: &str,
    mount: &str,
    endpoint: &str,
    pairs: &[(&str, &str)],
) -> RequestBuilder {
    client
        .get(format!("{base}{mount}/rest/{endpoint}"))
        .query(&[
            ("u", "listener"),
            ("p", LISTENER_PASSWORD),
            ("f", "json"),
            ("c", "Amcfy"),
        ])
        .query(pairs)
}

#[tokio::test]
async fn 真实宿主认证缺参错误凭据与限频不能被转发头绕过() -> Result<()> {
    let (_directory, host, client) = fixture().await?;
    let result = async {
        let base = base(&host);
        for (credentials, code) in [
            (vec![("u", "admin")], 10),
            (vec![("u", "admin"), ("t", "missing-salt")], 10),
            (vec![("u", "admin"), ("p", "enc:ff")], 40),
            (
                vec![("u", "admin"), ("t", "invalid-token"), ("s", "salt")],
                40,
            ),
            (vec![("apiKey", "invalid-key")], 40),
            (vec![("apiKey", "invalid-key"), ("u", "admin")], 43),
        ] {
            failure(
                client
                    .get(format!("{base}/subsonic/rest/getUser.view"))
                    .query(&credentials)
                    .query(&[("f", "json")]),
                StatusCode::OK,
                code,
            )
            .await?;
        }
        // 宿主按账号和真实客户端 IP 计数；客户端伪造的请求标识/IP 不得重置预算。
        for attempt in 0..20 {
            failure(
                client
                    .get(format!("{base}/rest/ping.view"))
                    .header("x-lxsc-request-id", format!("forged-{attempt}"))
                    .header("x-lxsc-client-ip", format!("198.51.100.{}", attempt + 1))
                    .query(&[("u", "blocked-account"), ("p", "wrong"), ("f", "json")]),
                StatusCode::OK,
                40,
            )
            .await?;
        }
        let response = client
            .get(format!("{base}/subsonic/rest/ping.view"))
            .query(&[("u", "blocked-account"), ("p", "wrong"), ("f", "json")])
            .send()
            .await?;
        ensure!(
            response.status() == StatusCode::TOO_MANY_REQUESTS,
            "真实认证限频没有映射为 429"
        );
        let seconds = response
            .headers()
            .get(header::RETRY_AFTER)
            .context("限频缺少 Retry-After")?
            .to_str()?
            .parse::<u64>()?;
        ensure!((1..=60).contains(&seconds), "限频重试时间不是正的秒数");
        let value: Value = response.json().await?;
        ensure!(
            value["subsonic-response"]["error"]["code"] == 0,
            "限频没有保留 Subsonic 错误外壳"
        );
        Ok(())
    }
    .await;
    host.shutdown().await?;
    result
}

#[tokio::test]
async fn 真实宿主歌单收藏评分队列与播放上报和网页共享持久状态() -> Result<()> {
    let (_directory, host, client) = fixture().await?;
    let result = async {
        let base = base(&host);
        let cookie = cookie(&client, &base).await?;
        web(&client, &base, &cookie, Method::POST, "/users", Some(json!({"name":"listener","password":LISTENER_PASSWORD,"isAdmin":false,"quality":"320k"}))).await?;
        let search = call(&client, &base, "search3", &[("query", "本地")]).await?;
        let artist = search["searchResult3"]["artist"][0]["id"].as_str().context("歌手 ID 缺失")?;
        let album = search["searchResult3"]["album"][0]["id"].as_str().context("专辑 ID 缺失")?;
        let created = success(client.post(format!("{base}/subsonic/rest/createPlaylist.view"))
            .form(&[("u","admin"),("p",PASSWORD),("f","json"),("name","真实歌单<&>"),("comment","初始备注"),("public","false"),("songId","tr-sx-sample"),("songId","tr-sx-sample"),("songId","tr-sx-second")])).await?;
        let id = created["playlist"]["id"].as_str().context("真实歌单 ID 缺失")?;
        ensure!(created["playlist"]["songCount"] == 3 && created["playlist"]["entry"].as_array().context("歌单曲目不是数组")?.len() == 3, "创建歌单丢失重复项或计数不一致");
        let saved = web(&client, &base, &cookie, Method::GET, &format!("/library/playlists/{id}"), None).await?;
        ensure!(saved["playlist"]["trackIds"] == json!(["tr-sx-sample","tr-sx-sample","tr-sx-second"]), "Subsonic 写入没有在真实资料库中保序落库");
        for mount in ["", "/subsonic"] {
            for endpoint in ["search2", "search3"] {
                let root = success(request(&client, &base, Method::GET, mount, endpoint, &[("query", "")])).await?;
                let result = &root[if endpoint == "search2" { "searchResult2" } else { "searchResult3" }];
                ensure!(result["song"].as_array().context("空查询不是歌曲数组")?.len() == 2 && result["album"][0]["songCount"] == 2, "空查询没有返回去重后的真实用户资料库");
            }
            failure(listener_request(&client, &base, mount, "getPlaylist", &[("id", id)]), StatusCode::OK, 50).await?;
            failure(listener_request(&client, &base, mount, "updatePlaylist", &[("playlistId", id),("name", "越权改名")]), StatusCode::OK, 50).await?;
            failure(listener_request(&client, &base, mount, "createPlaylist", &[("playlistId", id)]), StatusCode::OK, 50).await?;
            failure(listener_request(&client, &base, mount, "deletePlaylist", &[("id", id)]), StatusCode::OK, 50).await?;
        }
        call(&client, &base, "updatePlaylist", &[("playlistId", id),("name", "真实改名"),("comment", ""),("songIndexToRemove", "1"),("songIdToAdd", "tr-sx-second")]).await?;
        let changed = call(&client, &base, "getPlaylist", &[("id", id)]).await?;
        ensure!(changed["playlist"]["name"] == "真实改名" && changed["playlist"]["comment"] == "", "歌单元数据更新没有生效");
        ensure!(changed["playlist"]["entry"].as_array().context("修改后曲目不是数组")?.iter().map(|track| track["id"].as_str().unwrap_or_default()).collect::<Vec<_>>() == ["tr-sx-second","tr-sx-sample","tr-sx-second"], "按旧索引删除及前插新增曲目的顺序不正确");
        let replaced = call(&client, &base, "createPlaylist", &[("playlistId", id),("songId", "tr-sx-sample")]).await?;
        ensure!(replaced["playlist"]["songCount"] == 1 && replaced["playlist"]["name"] == "真实改名", "createPlaylist 替换现有歌单不可用");
        call(&client, &base, "updatePlaylist", &[("playlistId", id),("public", "true")]).await?;
        success(listener_request(&client, &base, "/subsonic", "getPlaylist", &[("id", id)])).await?;
        failure(listener_request(&client, &base, "", "deletePlaylist", &[("id", id)]), StatusCode::OK, 50).await?;
        call(&client, &base, "star", &[("id", "tr-sx-sample"),("artistId", artist),("albumId", album)]).await?;
        call(&client, &base, "setRating", &[("id", "tr-sx-sample"),("rating", "5")]).await?;
        let starred = call(&client, &base, "getStarred2", &[]).await?;
        for kind in ["song", "artist", "album"] {
            ensure!(starred["starred2"][kind].as_array().context("收藏不是数组")?.len() == 1, "真实宿主没有保存 {kind} 收藏");
        }
        let song = call(&client, &base, "getSong", &[("id", "tr-sx-sample")]).await?;
        ensure!(song["song"]["userRating"] == 5 && song["song"]["starred"].is_string(), "评分/收藏没有修饰曲目响应");
        let ratings = web(&client, &base, &cookie, Method::GET, "/library/ratings", None).await?;
        ensure!(ratings["items"] == json!([{"trackId":"tr-sx-sample","rating":5}]), "网页没有读到 Subsonic 评分");
        call(&client, &base, "savePlayQueue", &[("id", "tr-sx-sample"),("id", "tr-sx-sample"),("id", "tr-sx-second"),("current", "tr-sx-second"),("position", "1250"),("c", "Amcfy")]).await?;
        let queue = success(request(&client, &base, Method::GET, "/subsonic", "getPlayQueue", &[])).await?;
        ensure!(queue["playQueue"]["position"] == 1250 && queue["playQueue"]["changedBy"] == "Amcfy" && queue["playQueue"]["entry"].as_array().context("队列不是数组")?.len() == 3, "真实队列丢失位置、客户端或重复项");
        let queue = web(&client, &base, &cookie, Method::GET, "/library/queue", None).await?;
        ensure!(queue["queue"]["trackIds"] == json!(["tr-sx-sample","tr-sx-sample","tr-sx-second"]), "队列没有持久化到宿主");
        call(&client, &base, "scrobble", &[("id", "tr-sx-second"),("submission", "false"),("c", "Amcfy")]).await?;
        let playing = call(&client, &base, "getNowPlaying", &[]).await?;
        ensure!(playing["nowPlaying"]["entry"][0]["id"] == "tr-sx-second" && playing["nowPlaying"]["entry"][0]["playerName"] == "Amcfy", "started 没有更新正在播放");
        let stats = web(&client, &base, &cookie, Method::GET, "/stats?range=all", None).await?;
        ensure!(stats["plays"] == 0, "started 被误计为 played");
        let at = (now_ms() - 60_000).to_string();
        for _ in 0..2 {
            call(&client, &base, "scrobble", &[("id", "tr-sx-second"),("submission", "true"),("time", &at),("session", "subsonic-e2e-session"),("c", "Amcfy")]).await?;
        }
        let stats = web(&client, &base, &cookie, Method::GET, "/stats?range=all", None).await?;
        ensure!(stats["plays"] == 1 && stats["clientMs"] == 12_345 && stats["webMs"] == 0, "played 没有按客户端防重计入真实收听统计：{stats}");
        let history = web(&client, &base, &cookie, Method::GET, "/stats/history?page=1&limit=10", None).await?;
        ensure!(history["total"] == 1 && history["items"][0]["playedAt"].as_i64() == Some(at.parse()?), "上报时间戳被截断或重复写入历史");
        for kind in ["recent", "frequent"] {
            let albums = call(&client, &base, "getAlbumList2", &[("type", kind)]).await?;
            ensure!(albums["albumList2"]["album"].as_array().context("历史专辑不是数组")?.len() == 1, "播放历史未反映到 {kind} 列表");
        }
        call(&client, &base, "unstar", &[("id", "tr-sx-sample"),("artistId", artist),("albumId", album)]).await?;
        call(&client, &base, "setRating", &[("id", "tr-sx-sample"),("rating", "0")]).await?;
        let cleared = call(&client, &base, "getSong", &[("id", "tr-sx-sample")]).await?;
        ensure!(cleared["song"].get("starred").is_none() && cleared["song"].get("userRating").is_none(), "取消收藏或零分清除没有生效");
        call(&client, &base, "savePlayQueue", &[]).await?;
        ensure!(call(&client, &base, "getPlayQueue", &[]).await?["playQueue"]["entry"] == json!([]), "空队列未正常保存");
        let empty = call(&client, &base, "createPlaylist", &[("playlistId", id)]).await?;
        ensure!(empty["playlist"]["songCount"] == 0 && empty["playlist"]["entry"] == json!([]), "清空现有歌单失败");
        call(&client, &base, "deletePlaylist", &[("id", id)]).await?;
        failure(request(&client, &base, Method::GET, "", "getPlaylist", &[("id", id)]), StatusCode::OK, 70).await?;
        Ok(())
    }.await;
    host.shutdown().await?;
    result
}

#[tokio::test]
async fn 真实宿主榜单分页只读目录与结构化歌词完全离线可用() -> Result<()> {
    let (_directory, host, client) = fixture().await?;
    let result = async {
        let base = base(&host);
        let cookie = cookie(&client, &base).await?;
        web(&client, &base, &cookie, Method::PUT, "/settings", Some(json!({"showBoards":true,"boardSources":["sx"],"boardSelections":{"sx":["hot"]}}))).await?;
        let search = call(&client, &base, "search3", &[("query", "本地")]).await?;
        let artist_id = search["searchResult3"]["artist"][0]["id"].as_str().context("歌手 ID 缺失")?;
        call(&client, &base, "star", &[("id", "tr-sx-sample"),("artistId", artist_id)]).await?;
        for mount in ["", "/subsonic"] {
            let summary = success(request(&client, &base, Method::GET, mount, "getPlaylists", &[])).await?;
            let board = summary["playlists"]["playlist"].as_array().context("榜单摘要不是数组")?.iter().find(|item| item["id"] == "lb-sx-hot").context("真实榜单没有进入歌单列表")?;
            ensure!(board["songCount"].as_u64().is_some_and(|count| count > 0), "榜单摘要被客户端当成空歌单");
            let board = success(request(&client, &base, Method::GET, mount, "getPlaylist", &[("id", "lb-sx-hot")])).await?;
            let entries = board["playlist"]["entry"].as_array().context("榜单详情不是数组")?;
            ensure!(board["playlist"]["songCount"] == 2 && entries.iter().map(|entry| entry["id"].as_str().unwrap_or_default()).collect::<Vec<_>>() == ["tr-sx-sample","tr-sx-second"], "整榜没有消费实际的两页歌曲");
            for (endpoint, key) in [("createPlaylist", "playlistId"),("updatePlaylist", "playlistId"),("deletePlaylist", "id")] {
                failure(request(&client, &base, Method::GET, mount, endpoint, &[(key, "lb-sx-hot")]), StatusCode::OK, 50).await?;
            }
            let root = success(request(&client, &base, Method::GET, mount, "getMusicDirectory", &[("id", "1")])).await?;
            let children = root["directory"]["child"].as_array().context("根目录子项不是数组")?;
            ensure!(children.iter().any(|child| child["id"] == "dir-sx") && children.iter().any(|child| child["id"] == "ad-root"), "根目录缺少真实平台或歌手入口");
            let platform = success(request(&client, &base, Method::GET, mount, "getMusicDirectory", &[("id", "dir-sx")])).await?;
            ensure!(platform["directory"]["child"][0]["id"] == "lb-sx-hot" && platform["directory"]["child"][0]["parent"] == "dir-sx", "平台榜单目录父子关系不正确");
            let board = success(request(&client, &base, Method::GET, mount, "getMusicDirectory", &[("id", "lb-sx-hot")])).await?;
            ensure!(board["directory"]["parent"] == "dir-sx" && board["directory"]["child"].as_array().context("榜单曲目不是数组")?.len() == 2, "榜单目录曲目与歌单详情不一致");
            for category in ["ad-seen", "ad-search", "ad-starred"] {
                let artists = success(request(&client, &base, Method::GET, mount, "getMusicDirectory", &[("id", category)])).await?;
                let children = artists["directory"]["child"].as_array().context("歌手目录不是数组")?;
                ensure!(!children.is_empty() && children.iter().all(|child| child["parent"] == category), "真实歌手目录子项父级没有指向当前分类");
            }
            let artist = success(request(&client, &base, Method::GET, mount, "getMusicDirectory", &[("id", artist_id)])).await?;
            let page_id = artist["directory"]["child"][0]["id"].as_str().context("专辑分页目录 ID 缺失")?;
            let page = success(request(&client, &base, Method::GET, mount, "getMusicDirectory", &[("id", page_id)])).await?;
            ensure!(page["directory"]["parent"] == artist_id && page["directory"]["child"][0]["id"].as_str().is_some_and(|id| id.starts_with("al-")), "歌手专辑分页目录不可反解");
            let lyrics = success(request(&client, &base, Method::GET, mount, "getLyricsBySongId", &[("id", "tr-sx-sample")])).await?;
            let variants = lyrics["lyricsList"]["structuredLyrics"].as_array().context("结构化歌词不是数组")?;
            ensure!(variants.len() == 2 && variants[0]["synced"] == true && variants[0]["offset"] == -250, "同步歌词或偏移丢失");
            ensure!(variants[0]["line"] == json!([{"start":1500,"value":"本地同步行"},{"start":3200,"value":"本地同步行"},{"start":4001,"value":"本地第二行"}]), "多时间标签与毫秒精度未保留");
            ensure!(variants[1]["lang"] == "zho" && variants[1]["offset"] == -250 && variants[1]["line"][0]["value"] == "本地翻译行", "歌词翻译没有继承偏移");
            let lyrics = success(request(&client, &base, Method::GET, mount, "getLyrics", &[("artist", "本地测试歌手"),("title", "本地测试歌曲")])).await?;
            let text = lyrics["lyrics"]["value"].as_str().context("传统歌词没有正文")?;
            ensure!(text.contains("[offset:-250]") && text.contains("本地同步行") && text.contains("本地翻译行"), "传统歌词未使用本地平台歌词");
        }
        Ok(())
    }.await;
    host.shutdown().await?;
    result
}

async fn audio_host(stream_mode: &str) -> Result<(TempDir, Db, Host)> {
    let directory = fixture_directory().await?;
    stage(
        directory.path(),
        SOURCE_MANIFEST,
        env!("CARGO_BIN_EXE_subsonic-test-platform"),
    )?;
    let db = Db::open(directory.path()).await?;
    db.set_setting("networkAllowPrivate", "true").await?;
    db.set_setting("streamMode", &json!(stream_mode).to_string())
        .await?;
    let host = start(directory.path(), true).await?;
    Ok((directory, db, host))
}

async fn add_audio_source(host: &Host, client: &Client, cookie: &str, url: &str) -> Result<String> {
    ready(host, &[SOURCE]).await?;
    let source = web(
        client,
        &base(host),
        cookie,
        Method::POST,
        "/sources/instances",
        Some(json!({
            "pluginId": SOURCE,
            "name": "Subsonic 离线音源",
            "enabled": true,
            "fields": {"url": url}
        })),
    )
    .await?;
    ensure!(source["state"] == "ready", "真实音源实例未装载：{source}");
    Ok(source["id"].as_str().context("缺少音源实例 ID")?.to_owned())
}

#[tokio::test]
async fn 真实宿主强制直链并发_head_和_get_共用一次准备且仅_get_记录播放() -> Result<()> {
    let gate = Arc::new(ProbeGate::default());
    let upstream = local_audio(Some(gate.clone())).await?;
    let (_directory, db, host) = audio_host("force_redirect").await?;
    let result = async {
        let client = client()?;
        let base = base(&host);
        let cookie = cookie(&client, &base).await?;
        let id = add_audio_source(&host, &client, &cookie, &upstream.url).await?;
        let redirect = async |method: Method| {
            let response = request(
                &client,
                &base,
                method.clone(),
                "",
                "stream",
                &[("id", "tr-sx-sample"), ("quality", "320k"), ("c", "Amcfy")],
            )
            .send()
            .await?;
            // 宿主逐请求校验票据绑定的方法，每张票据只能消费一次。
            ensure!(
                response.status() == StatusCode::FOUND
                    && response.headers()[header::LOCATION] == upstream.url,
                "{method} 未直接跳转到本地音频"
            );
            ensure!(response.bytes().await?.is_empty(), "{method} 跳转包含正文");
            Result::<()>::Ok(())
        };

        // 在 HEAD 的首段探测尚未返回时发起 GET，等 GET 取到元数据再放行探测。
        let get = async {
            gate.started.notified().await;
            ensure!(playback_logs(&db).await? == 0, "HEAD 误记为播放");
            redirect(Method::GET).await
        };
        let release = async {
            while !db
                .main_read(|connection| {
                    Ok(connection.query_row(
                        "SELECT EXISTS(SELECT 1 FROM playback_events WHERE stage = 'metadata')",
                        [],
                        |row| row.get::<_, bool>(0),
                    )?)
                })
                .await?
            {
                sleep(Duration::from_millis(10)).await;
            }
            gate.release.notify_one();
            Ok(())
        };
        timeout(Duration::from_secs(10), async {
            tokio::try_join!(redirect(Method::HEAD), get, release)
        })
        .await
        .context("等待 HEAD 探测与 GET 准备重叠超时")??;
        ensure!(playback_logs(&db).await? == 1, "并发请求应只记录一次 GET");

        redirect(Method::HEAD).await?;
        ensure!(playback_logs(&db).await? == 1, "缓存命中的 HEAD 误记为播放");
        redirect(Method::GET).await?;
        let logs = web(&client, &base, &cookie, Method::GET, "/playback/logs", None).await?;
        ensure!(
            logs["total"] == 2
                && logs["items"][1]["status"] == "302"
                && logs["items"][1]["cached"] == false
                && logs["items"][0]["cached"] == true,
            "并发 GET 应共用冷启动准备，后续 GET 应命中缓存"
        );
        let stats = web(
            &client,
            &base,
            &cookie,
            Method::GET,
            &format!("/sources/instances/{id}/statistics"),
            None,
        )
        .await?;
        ensure!(
            stats["total"]["calls"] == 1 && stats["total"]["attempts"] == 1,
            "应只向音源取链一次：{}",
            stats["total"]
        );
        let requests = upstream.state.requests.lock().unwrap();
        ensure!(
            requests.len() == 1
                && requests[0]
                    .get(header::RANGE)
                    .is_some_and(|range| range.as_bytes().starts_with(b"bytes=0-")),
            "上游应只收到一次首段探测，实际请求数为 {}",
            requests.len()
        );
        Ok(())
    }
    .await;
    host.shutdown().await?;
    result
}

#[tokio::test]
async fn amcfy_直链被拒后从头重试换链且仅本会话续播沿用备用链() -> Result<()> {
    let upstreams = [local_audio(None).await?, local_audio(None).await?];
    let (_directory, db, host) = audio_host("force_redirect").await?;
    let result = async {
        let client = client()?;
        let base = base(&host);
        let cookie = cookie(&client, &base).await?;
        for upstream in &upstreams {
            add_audio_source(&host, &client, &cookie, &upstream.url).await?;
        }
        let redirect = async |session: &str, range: &str| {
            let response = request(
                &client,
                &base,
                Method::GET,
                "",
                "stream",
                &[
                    ("id", "tr-sx-sample"),
                    ("quality", "320k"),
                    ("c", "Amcfy"),
                    ("session", session),
                ],
            )
            .header(header::RANGE, range)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
            ensure!(response.status() == StatusCode::FOUND, "取流未返回 302");
            let location = response.headers().get(header::LOCATION).context("缺少跳转地址")?;
            upstreams
                .iter()
                .position(|upstream| location == upstream.url.as_str())
                .context("跳转目标超出本地测试音源")
        };
        let follow = async |index: usize, range: &str| {
            client
                .get(&upstreams[index].url)
                .header("x-test-player", "Amcfy")
                .header(header::RANGE, range)
                .send()
                .await
                .map_err(reqwest::Error::without_url)
        };

        // 按首次实际跳转选择拒绝客户端的音源，宿主探测始终能读到音频。
        let first = redirect("phone", "bytes=0-").await?;
        upstreams[first].state.reject_player.store(true, Ordering::Relaxed);
        ensure!(follow(first, "bytes=0-").await?.status() == StatusCode::FORBIDDEN, "首链未拒绝客户端");
        sleep(Duration::from_millis(500)).await;
        let retry = redirect("phone", "bytes=0-").await?;
        ensure!(retry != first, "从头重试仍返回刚被拒绝的直链");
        let audio = follow(retry, "bytes=0-").await?;
        ensure!(
            audio.status() == StatusCode::PARTIAL_CONTENT
                && audio.bytes().await?.as_ref() == upstreams[retry].state.bytes.as_slice(),
            "客户端未从备用链取得完整音频"
        );
        let range = "bytes=4096-";
        let resumed = redirect("phone", range).await?;
        ensure!(resumed == retry, "续播未沿用备用链");
        let part = follow(resumed, range).await?;
        let bytes = &upstreams[retry].state.bytes;
        ensure!(
            part.status() == StatusCode::PARTIAL_CONTENT
                && part.headers()[header::CONTENT_RANGE] == format!("bytes 4096-{}/{}", bytes.len() - 1, bytes.len())
                && part.bytes().await?.as_ref() == &bytes[4096..],
            "备用链续播未返回指定偏移的音频字节"
        );
        ensure!(redirect("tablet", "bytes=0-").await? == first, "换链影响了另一会话");
        let stages: i64 = db.main_read(|connection| {
            Ok(connection.query_row(
                "SELECT count(DISTINCT stage) FROM playback_events WHERE stage IN ('redirect_retry','redirect_alternative')",
                [],
                |row| row.get(0),
            )?)
        }).await?;
        ensure!(stages == 2, "缺少直链重试或换链事件");
        Ok(())
    }
    .await;
    host.shutdown().await?;
    result
}

#[tokio::test]
async fn 真实宿主音频字节续传下载与预检由音源准备和宿主交付() -> Result<()> {
    let upstream = local_audio(None).await?;
    let (_directory, db, host) = audio_host("proxy").await?;
    let result = async {
        timeout(Duration::from_secs(15), async {
            loop {
                if host.supervisor().status(SOURCE).is_some_and(|state| state.state == PluginState::Ready) { break; }
                sleep(Duration::from_millis(20)).await;
            }
        }).await.context("真实音源插件未就绪")?;
        let client = client()?;
        let base = base(&host);
        let cookie = cookie(&client, &base).await?;
        let source = web(&client, &base, &cookie, Method::POST, "/sources/instances", Some(json!({"pluginId":SOURCE,"name":"Subsonic 离线音源","enabled":true,"fields":{"url":upstream.url}}))).await?;
        ensure!(source["state"] == "ready", "真实音源实例未装载：{source}");
        ensure!(playback_logs(&db).await? == 0, "新夹具已经产生播放记录");
        for mount in ["", "/subsonic"] {
            for endpoint in ["stream", "download"] {
                let head = request(&client, &base, Method::HEAD, mount, endpoint, &[("id", "tr-sx-sample"),("quality", "320k")]).send().await?;
                ensure!(head.status() == StatusCode::OK && head.headers()[header::CONTENT_TYPE] == "audio/mpeg" && head.headers()[header::CONTENT_LENGTH] == upstream.state.bytes.len().to_string(), "HEAD 未返回真实音频头");
                ensure!(head.bytes().await?.is_empty(), "HEAD 不应返回音频正文");
            }
            let download = request(&client, &base, Method::GET, mount, "download", &[("id", "tr-sx-sample"),("quality", "320k")]).send().await?;
            ensure!(download.status() == StatusCode::OK, "真实下载失败");
            let disposition = download.headers().get(header::CONTENT_DISPOSITION).context("下载没有文件名")?.to_str()?;
            ensure!(disposition.is_ascii() && disposition.starts_with("attachment;") && disposition.contains("filename*=UTF-8''%E6%9C%AC%E5%9C%B0") && disposition.ends_with(".mp3"), "中文下载名不是安全 RFC 5987 格式");
            ensure!(download.bytes().await?.as_ref() == upstream.state.bytes.as_slice(), "下载没有返回真实 MP3 字节");
        }
        ensure!(playback_logs(&db).await? == 0, "HEAD 或下载被误记为播放尝试");
        for mount in ["", "/subsonic"] {
            let stream = request(&client, &base, Method::GET, mount, "stream", &[("id", "tr-sx-sample"),("quality", "320k")])
                .header(header::AUTHORIZATION, "Bearer client-secret")
                .header(header::COOKIE, &cookie)
                .header("x-lxsc-client-ip", "198.51.100.88")
                .header("x-lxsc-request-id", "forged-stream-id")
                .send().await?;
            ensure!(stream.status() == StatusCode::OK && stream.headers()[header::ETAG] == AUDIO_ETAG && stream.headers()[header::ACCEPT_RANGES] == "bytes", "真实流媒体头缺失");
            ensure!(!stream.headers().keys().any(|name| name.as_str().starts_with("x-lxsc-")), "宿主交付指令泄露到客户端");
            ensure!(stream.bytes().await?.as_ref() == upstream.state.bytes.as_slice(), "流媒体没有输出真实 MP3 字节");
            let ranged = request(&client, &base, Method::GET, mount, "download", &[("id", "tr-sx-sample"),("quality", "320k")])
                .header(header::RANGE, "bytes=10-99").header(header::IF_RANGE, AUDIO_ETAG).send().await?;
            ensure!(ranged.status() == StatusCode::PARTIAL_CONTENT && ranged.headers()[header::CONTENT_RANGE] == format!("bytes 10-99/{}", upstream.state.bytes.len()), "下载续传没有返回精确 206 范围");
            ensure!(ranged.bytes().await?.as_ref() == &upstream.state.bytes[10..100], "下载续传字节偏移错误");
            failure(request(&client, &base, Method::GET, mount, "download", &[("id", "tr-sx-sample"),("quality", "320k")]).header(header::RANGE, "bytes=10-").header(header::IF_RANGE, "\"stale\""), StatusCode::RANGE_NOT_SATISFIABLE, 0).await?;
            failure(request(&client, &base, Method::GET, mount, "download", &[("id", "tr-sx-sample"),("quality", "320k")]).header(header::RANGE, "bytes=10-"), StatusCode::RANGE_NOT_SATISFIABLE, 0).await?;
        }
        ensure!(playback_logs(&db).await? == 2, "只有两次 GET stream 才应记录播放尝试");
        let stats = web(&client, &base, &cookie, Method::GET, "/stats?range=all", None).await?;
        ensure!(stats["plays"] == 0, "音频准备/交付被误当成明确 played 上报");
        web(&client, &base, &cookie, Method::PUT, "/settings", Some(json!({"streamMode":"redirect"}))).await?;
        let redirect = request(&client, &base, Method::GET, "/subsonic", "download", &[("id", "tr-sx-sample"),("quality", "320k")]).send().await?;
        ensure!(redirect.status() == StatusCode::FOUND && redirect.headers()[header::LOCATION] == upstream.url && redirect.headers().contains_key(header::CONTENT_DISPOSITION), "自动模式没有由宿主执行带下载名的跳转");
        ensure!(redirect.bytes().await?.is_empty(), "跳转不应携带伪音频正文");
        let proxy = request(&client, &base, Method::GET, "", "download", &[("id", "tr-sx-sample"),("quality", "320k"),("proxy", "true")]).send().await?;
        ensure!(proxy.status() == StatusCode::OK && proxy.bytes().await?.as_ref() == upstream.state.bytes.as_slice(), "显式 proxy 参数未覆盖宿主跳转设置");
        ensure!(playback_logs(&db).await? == 2, "跳转或显式代理下载误记为播放");
        let captures = upstream.state.requests.lock().unwrap();
        ensure!(!captures.is_empty(), "本地上游没有收到真实宿主探测和音频请求");
        for headers in captures.iter() {
            ensure!(!headers.contains_key(header::AUTHORIZATION) && !headers.contains_key(header::COOKIE) && !headers.keys().any(|name| name.as_str().starts_with("x-lxsc-")), "客户端敏感头被转发给音频上游");
            ensure!(!format!("{headers:?}").contains(PASSWORD), "客户端口令进入音频上游请求");
        }
        Ok(())
    }.await;
    host.shutdown().await?;
    result
}

#[tokio::test]
async fn 真实宿主上传封面缩放条件请求与缓存仍服从歌单权限() -> Result<()> {
    let (_directory, host, client) = fixture().await?;
    let result = async {
        let base = base(&host);
        let cookie = cookie(&client, &base).await?;
        web(&client, &base, &cookie, Method::POST, "/users", Some(json!({"name":"listener","password":LISTENER_PASSWORD,"isAdmin":false,"quality":"320k"}))).await?;
        let playlist = call(&client, &base, "createPlaylist", &[("name", "真实上传封面歌单"),("public", "false")]).await?;
        let playlist_id = playlist["playlist"]["id"].as_str().context("上传封面歌单 ID 缺失")?;
        let mut output = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(72, 40).write_to(&mut output, ImageFormat::Png)?;
        let uploaded = web(&client, &base, &cookie, Method::POST, "/library/playlists/cover", Some(json!({"contentType":"image/png","dataB64":STANDARD.encode(output.get_ref())}))).await?;
        let cover_id = uploaded["coverId"].as_str().context("上传封面 ID 缺失")?;
        web(&client, &base, &cookie, Method::PATCH, &format!("/library/playlists/{playlist_id}"), Some(json!({"coverId":cover_id}))).await?;
        let get_cover = || request(&client, &base, Method::GET, "/subsonic", "getCoverArt.view", &[("id", cover_id)]);
        let original = get_cover().send().await?;
        let etag = original.headers()[header::ETAG].clone();
        let modified = original.headers()[header::LAST_MODIFIED].clone();
        ensure!(original.status() == StatusCode::OK && original.bytes().await?.as_ref() == output.get_ref().as_slice(), "省略尺寸应返回上传原图");
        let zero = get_cover().query(&[("size", "0")]).send().await?;
        ensure!(
            zero.status() == StatusCode::OK && zero.headers()[header::CONTENT_TYPE] == "image/png"
                && zero.headers()[header::ETAG] == etag && zero.bytes().await?.as_ref() == output.get_ref().as_slice(),
            "size=0 应复用原图与校验值"
        );
        let cached = get_cover().query(&[("size", "00")]).header(header::IF_NONE_MATCH, etag).send().await?;
        ensure!(cached.status() == StatusCode::NOT_MODIFIED && cached.bytes().await?.is_empty(), "size=00 应命中原图的条件请求");
        for mount in ["", "/subsonic"] {
            let post_cover = |id: &str, user: &str, password: &str| {
                client.post(format!("{base}{mount}/rest/getCoverArt.view")).form(&[
                    ("u", user),
                    ("p", password),
                    ("v", "1.16.1"),
                    ("c", "Amcfy"),
                    ("f", "json"),
                    ("id", id),
                    ("size", "32"),
                ])
            };
            for id in [playlist_id, cover_id] {
                let first = request(&client, &base, Method::GET, mount, "getCoverArt", &[("id", id),("size", "32")]).send().await?;
                ensure!(first.status() == StatusCode::OK && first.headers()[header::CONTENT_TYPE] == "image/png" && first.headers()["x-content-type-options"] == "nosniff", "上传图片没有经过真实宿主封面交付");
                ensure!(!first.headers().keys().any(|name| name.as_str().starts_with("x-lxsc-")), "封面交付票据泄露到客户端");
                let etag = first.headers()[header::ETAG].clone();
                ensure!(
                    first.headers().get(header::LAST_MODIFIED) == (id == cover_id).then_some(&modified),
                    "只有固定封面 ID 可用图片的上传时间校验缓存"
                );
                let length = first.headers()[header::CONTENT_LENGTH].clone();
                let bytes = first.bytes().await?;
                let image = image::load_from_memory(&bytes)?;
                ensure!(image.width() == 32 && image.height() > 0 && image.height() < 32 && length == bytes.len().to_string(), "真实上传图没有按尺寸缩放或长度不准确");
                let post = post_cover(id, "admin", PASSWORD).send().await?;
                ensure!(post.status() == StatusCode::OK, "封面表单 POST 返回 HTTP {}", post.status());
                ensure!(
                    post.headers()[header::CACHE_CONTROL] == "private, no-store",
                    "封面表单 POST 的图片响应必须禁止缓存"
                );
                ensure!(
                    post.headers()[header::CONTENT_TYPE] == "image/png" && post.bytes().await? == bytes,
                    "封面表单 POST 与 GET 返回的 PNG 不一致"
                );
                let dated = post_cover(id, "admin", PASSWORD)
                    .header(header::IF_MODIFIED_SINCE, modified.clone())
                    .send()
                    .await?;
                ensure!(
                    dated.status() == StatusCode::OK && dated.bytes().await? == bytes,
                    "封面 POST 应忽略 If-Modified-Since"
                );
                let matched = post_cover(id, "admin", PASSWORD)
                    .header(header::IF_NONE_MATCH, format!("W/{}", etag.to_str()?))
                    .send()
                    .await?;
                ensure!(
                    matched.headers()[header::CACHE_CONTROL] == "private, no-store",
                    "封面表单 POST 的条件失败响应必须禁止缓存"
                );
                ensure!(
                    matched.status() == StatusCode::PRECONDITION_FAILED && matched.bytes().await?.is_empty(),
                    "封面 POST 命中 If-None-Match 应返回空正文 412"
                );
                let head = request(&client, &base, Method::HEAD, mount, "getCoverArt", &[("id", id),("size", "32")]).send().await?;
                ensure!(head.status() == StatusCode::OK && head.headers()[header::CONTENT_LENGTH] == length && head.headers()[header::ETAG] == etag && head.bytes().await?.is_empty(), "上传封面 HEAD 与 GET 不一致");
                let unchanged = request(&client, &base, Method::GET, mount, "getCoverArt", &[("id", id),("size", "32")]).header(header::IF_NONE_MATCH, format!("W/{}", etag.to_str()?)).send().await?;
                ensure!(unchanged.status() == StatusCode::NOT_MODIFIED && unchanged.bytes().await?.is_empty(), "上传封面条件请求没有返回空正文 304");
            }
            failure(listener_request(&client, &base, mount, "getCoverArt", &[("id", playlist_id)]), StatusCode::OK, 50).await?;
            failure(listener_request(&client, &base, mount, "getCoverArt", &[("id", cover_id)]), StatusCode::OK, 70).await?;
            for (id, code) in [(playlist_id, 50), (cover_id, 70)] {
                let private = post_cover(id, "listener", LISTENER_PASSWORD).header(header::IF_NONE_MATCH, "*");
                failure(private, StatusCode::OK, code).await?;
            }
        }
        web(&client, &base, &cookie, Method::PATCH, &format!("/library/playlists/{playlist_id}"), Some(json!({"public":true}))).await?;
        let public = listener_request(&client, &base, "/subsonic", "getCoverArt", &[("id", playlist_id),("size", "32")]).send().await?;
        ensure!(public.status() == StatusCode::OK && image::load_from_memory(&public.bytes().await?)?.width() == 32, "公开歌单封面不能由普通用户读取");
        web(&client, &base, &cookie, Method::PATCH, &format!("/library/playlists/{playlist_id}"), Some(json!({"public":false}))).await?;
        failure(listener_request(&client, &base, "/subsonic", "getCoverArt", &[("id", playlist_id),("size", "32")]), StatusCode::OK, 50).await?;
        failure(listener_request(&client, &base, "", "getCoverArt", &[("id", cover_id),("size", "32")]), StatusCode::OK, 70).await?;
        Ok(())
    }.await;
    host.shutdown().await?;
    result
}

#[tokio::test]
async fn 真实宿主和插件重启后已签发歌手专辑_id仍能反解() -> Result<()> {
    let (directory, host, client) = fixture().await?;
    let identifiers = async {
        let root = call(
            &client,
            &base(&host),
            "search3",
            &[
                ("query", "本地"),
                ("songCount", "0"),
                ("artistCount", "1"),
                ("albumCount", "1"),
            ],
        )
        .await?;
        Ok::<_, anyhow::Error>((
            root["searchResult3"]["artist"][0]["id"]
                .as_str()
                .context("歌手 ID 缺失")?
                .to_owned(),
            root["searchResult3"]["album"][0]["id"]
                .as_str()
                .context("专辑 ID 缺失")?
                .to_owned(),
        ))
    }
    .await;
    host.shutdown().await?;
    let (artist, album) = identifiers?;
    let host = start(directory.path(), false).await?;
    let result = async {
        let base = base(&host);
        let artist = call(&client, &base, "getArtist", &[("id", &artist)]).await?;
        ensure!(
            artist["artist"]["name"] == "本地测试歌手",
            "重启后歌手映射丢失"
        );
        let album = call(&client, &base, "getAlbum", &[("id", &album)]).await?;
        ensure!(
            album["album"]["name"] == "本地测试专辑",
            "重启后专辑映射丢失"
        );
        ensure!(
            album["album"]["songCount"] == 1
                && album["album"]["song"]
                    .as_array()
                    .context("专辑曲目不是数组")?
                    .len()
                    == 1,
            "专辑详情字段不兼容"
        );
        Result::<()>::Ok(())
    }
    .await;
    host.shutdown().await?;
    result
}
