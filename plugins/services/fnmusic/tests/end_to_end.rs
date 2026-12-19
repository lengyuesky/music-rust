#![cfg(target_os = "linux")]
//! 真实宿主、官方飞牛进程与本插件目录内的离线平台夹具联调；不依赖公网。

use std::{
    env, fs,
    io::Cursor,
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, header},
    response::Response,
    routing::get,
};

use anyhow::{Context, Result, ensure};
use image::{DynamicImage, ImageFormat};
use lxsc_host::{Host, config::Config, db::Db, plugins::supervisor::PluginState};
use lxsc_proto::{LINUX_AMD64, LINUX_ARM64, Manifest};
use reqwest::{Client, Method, RequestBuilder, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::time::{sleep, timeout};

const PASSWORD: &str = "fnmusic-e2e-admin-password";
const NEXT_PASSWORD: &str = "fnmusic-e2e-changed-password";
const PLATFORM: &str = "fnmusic-test-platform";
const SOURCE: &str = "fnmusic-test-source";

struct Fixture {
    directory: tempfile::TempDir,
    host: Host,
    client: Client,
    root: String,
}

fn stage(data: &Path, manifest: Manifest, binary: &str) -> Result<()> {
    manifest.validate()?;
    let target = match env::consts::ARCH {
        "x86_64" => LINUX_AMD64,
        "aarch64" => LINUX_ARM64,
        _ => anyhow::bail!("缺少当前架构的离线夹具"),
    };
    let directory = data
        .join("plugins")
        .join(manifest.kind.directory())
        .join(&manifest.id);
    let executable = directory.join(&manifest.entry[target]);
    fs::create_dir_all(executable.parent().context("插件缺少入口目录")?)?;
    fs::copy(binary, &executable)?;
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755))?;
    fs::write(
        directory.join("plugin.json"),
        serde_json::to_vec(&manifest)?,
    )?;
    Ok(())
}

impl Fixture {
    async fn start() -> Result<Self> {
        Self::start_with_source(false).await
    }
    async fn start_with_source(with_source: bool) -> Result<Self> {
        let directory = tempfile::Builder::new()
            .prefix("fne2e-")
            .tempdir_in("/tmp")?;
        let platform: Manifest = serde_json::from_value(json!({
            "id":PLATFORM,"name":"飞牛离线测试平台","description":"真实飞牛测试的本地确定性元数据平台","version":env!("CARGO_PKG_VERSION"),"kind":"platform","protocol":1,
            "entry":{"linux-amd64":"bin/platform","linux-arm64":"bin/platform"},"settings":[],
            "platform":{"platforms":[{"id":"fa","name":"飞牛离线平台","capabilities":[
                "track","search.tracks","search.artists","search.albums","artist","artist.albums","album","lyric"]}]}
        }))?;
        stage(
            directory.path(),
            platform,
            env!("CARGO_BIN_EXE_fnmusic-test-platform"),
        )?;
        stage(
            directory.path(),
            serde_json::from_str(include_str!("../plugin.json"))?,
            env!("CARGO_BIN_EXE_lxsc-plugin-fnmusic"),
        )?;
        if with_source {
            stage(
                directory.path(),
                serde_json::from_value(json!({
                    "id":SOURCE,"name":"飞牛本地音源","description":"返回离线回归音频地址","version":env!("CARGO_PKG_VERSION"),"kind":"source","protocol":1,
                    "entry":{"linux-amd64":"bin/source","linux-arm64":"bin/source"},"settings":[],
                    "source":{"role":"normal","instances":"multiple","instance":{"payload":null,"fields":[{"key":"url","label":"本地音频","type":"string","required":true}]}}
                }))?,
                env!("CARGO_BIN_EXE_fnmusic-test-platform"),
            )?;
        }
        let db = Db::open(directory.path()).await?;
        if with_source {
            db.set_setting("networkAllowPrivate", "true").await?;
        }
        for (key, value) in [
            ("showBoards", "false"),
            ("searchSources", "[\"fa\"]"),
            ("customLyricsURL", "\"\""),
            ("customCoverURL", "\"\""),
            ("coverMode", "\"proxy\""),
        ] {
            db.set_setting(key, value).await?;
        }
        drop(db);
        let host = Host::start(Config {
            data_dir: directory.path().to_owned(),
            listen: "127.0.0.1:0".into(),
            admin_password: PASSWORD.into(),
            ..Config::default()
        })
        .await?;
        let mut plugins = vec!["fnmusic", PLATFORM];
        if with_source {
            plugins.push(SOURCE);
        }
        let ready = timeout(Duration::from_secs(20), async {
            loop {
                if plugins.iter().all(|id| {
                    host.supervisor()
                        .status(id)
                        .is_some_and(|status| status.state == PluginState::Ready)
                }) {
                    break;
                }
                sleep(Duration::from_millis(25)).await;
            }
        })
        .await;
        if ready.is_err() {
            host.shutdown().await?;
            anyhow::bail!("飞牛真实宿主测试插件未就绪");
        }
        let root = format!("http://{}", host.local_addr());
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(35))
            .build()?;
        Ok(Self {
            directory,
            host,
            client,
            root,
        })
    }
    fn request(&self, method: Method, mount: &str, path: &str, token: &str) -> RequestBuilder {
        let mut request = self
            .client
            .request(method, format!("{}{mount}{path}", self.root));
        if !token.is_empty() {
            request = request.bearer_auth(token);
        }
        request
    }
    fn get(&self, mount: &str, path: &str, token: &str) -> RequestBuilder {
        self.request(Method::GET, mount, path, token)
    }
    fn post(&self, mount: &str, path: &str, token: &str, body: Value) -> RequestBuilder {
        self.request(Method::POST, mount, path, token)
            .header("origin", &self.root)
            .header("sec-fetch-site", "same-origin")
            .json(&body)
    }
    async fn login(&self, mount: &str, password: &str) -> Result<String> {
        let response = self
            .post(
                mount,
                "/music/api/v1/user/password-login",
                "",
                json!({"username":"admin","password":password}),
            )
            .send()
            .await?;
        let status = response.status();
        ensure!(status == StatusCode::OK, "飞牛真实登录失败：{status}");
        let cookie = response
            .headers()
            .get("set-cookie")
            .context("飞牛登录缺少 Cookie")?
            .to_str()?;
        ensure!(
            cookie.contains(&format!("Path={mount}/music;")) && !cookie.contains("; Secure"),
            "Cookie 没有跟随真实挂载/HTTP 状态"
        );
        let value: Value = response.json().await?;
        Ok(value["data"]["userToken"]
            .as_str()
            .context("飞牛登录没有令牌")?
            .to_owned())
    }
}

async fn success(request: RequestBuilder) -> Result<Value> {
    let response = request.send().await?;
    let status = response.status();
    let text = response.text().await?;
    ensure!(
        status == StatusCode::OK,
        "真实飞牛请求失败 {status}：{text}"
    );
    let value: Value = serde_json::from_str(&text)?;
    ensure!(
        value["code"] == 0 && value["msg"] == "ok",
        "飞牛响应壳错误：{text}"
    );
    Ok(value["data"].clone())
}
async fn failure(request: RequestBuilder, expected: StatusCode) -> Result<()> {
    let response = request.send().await?;
    let status = response.status();
    let text = response.text().await?;
    ensure!(
        status == expected,
        "真实请求应返回 {expected}，实际 {status}：{text}"
    );
    let value: Value = serde_json::from_str(&text)?;
    ensure!(
        value["code"] == expected.as_u16() && value["data"].is_null(),
        "失败信封错误"
    );
    Ok(())
}
async fn web_success(request: RequestBuilder) -> Result<Value> {
    let response = request.send().await?;
    let status = response.status();
    let text = response.text().await?;
    ensure!(
        status == StatusCode::OK,
        "真实网页请求失败 {status}：{text}"
    );
    Ok(serde_json::from_str(&text)?)
}
fn no_private(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().all(no_private),
        Value::Object(fields) => !fields.contains_key("extra") && fields.values().all(no_private),
        _ => true,
    }
}
fn picture() -> Result<Vec<u8>> {
    let mut bytes = Cursor::new(Vec::new());
    DynamicImage::new_rgb8(240, 180).write_to(&mut bytes, ImageFormat::Png)?;
    Ok(bytes.into_inner())
}

const AUDIO_ETAG: &str = "\"fnmusic-local-audio-v1\"";

#[derive(Clone)]
struct AudioState {
    bytes: Arc<Vec<u8>>,
    requests: Arc<Mutex<Vec<HeaderMap>>>,
}
struct LocalAudio {
    url: String,
    state: AudioState,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for LocalAudio {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn serve_audio(State(state): State<AudioState>, request: Request) -> Response {
    state
        .requests
        .lock()
        .unwrap()
        .push(request.headers().clone());
    let total = state.bytes.len();
    let mut start = 0;
    let mut end = total - 1;
    let mut status = StatusCode::OK;
    if request
        .headers()
        .get(header::IF_RANGE)
        .is_none_or(|value| value == AUDIO_ETAG)
        && let Some(range) = request
            .headers()
            .get(header::RANGE)
            .and_then(|value| value.to_str().ok())
    {
        let selected = range
            .strip_prefix("bytes=")
            .and_then(|range| range.split_once('-'))
            .and_then(|(first, last)| {
                let start = first.parse::<usize>().ok()?;
                let end = if last.is_empty() {
                    total - 1
                } else {
                    last.parse::<usize>().ok()?.min(total - 1)
                };
                (start <= end && start < total).then_some((start, end))
            });
        let Some(selected) = selected else {
            return Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{total}"))
                .body(Body::empty())
                .unwrap();
        };
        (start, end) = selected;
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
async fn local_audio() -> Result<LocalAudio> {
    let output = timeout(
        Duration::from_secs(30),
        tokio::process::Command::new("ffmpeg")
            .kill_on_drop(true)
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=44100",
                "-t",
                // 与离线平台曲目的 120 秒一致，避免被宿主当作试听片段拒绝。
                "120",
                "-c:a",
                "libmp3lame",
                "-b:a",
                "320k",
                "-threads",
                "1",
                "-f",
                "mp3",
                "pipe:1",
            ])
            .output(),
    )
    .await
    .context("飞牛回归音频生成超时")??;
    ensure!(output.status.success(), "飞牛回归音频生成失败");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/audio", listener.local_addr()?);
    let state = AudioState {
        bytes: Arc::new(output.stdout),
        requests: Arc::new(Mutex::new(Vec::new())),
    };
    let app = Router::new()
        .route("/audio", get(serve_audio))
        .with_state(state.clone());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Ok(LocalAudio { url, state, task })
}
async fn playback_log_count(db: &Db) -> Result<i64> {
    db.main_read(|connection| {
        Ok(connection.query_row("SELECT count(*) FROM playback_logs", [], |row| row.get(0))?)
    })
    .await
}

#[tokio::test]
async fn 真实飞牛默认redirect及proxy续传成功_force_redirect拒绝且head不记播放诊断() -> Result<()> {
    let audio = local_audio().await?;
    let f = Fixture::start_with_source(true).await?;
    let result = async {
        let login = f
            .client
            .post(format!("{}/web/api/auth/login", f.root))
            .header("origin", &f.root)
            .json(&json!({"username":"admin","password":PASSWORD}))
            .send()
            .await?;
        ensure!(login.status() == StatusCode::OK, "飞牛回归网页登录失败");
        let cookie = login.headers()[header::SET_COOKIE]
            .to_str()?
            .split(';')
            .next()
            .context("缺少网页会话")?
            .to_owned();
        let web = |method: Method, path: &str| {
            f.client
                .request(method, format!("{}/web/api{path}", f.root))
                .header(header::COOKIE, &cookie)
                .header("origin", &f.root)
                .header("sec-fetch-site", "same-origin")
        };
        let source = web_success(
            web(Method::POST, "/sources/instances")
                .json(&json!({"pluginId":SOURCE,"name":"飞牛回归音源","fields":{"url":audio.url}})),
        )
        .await?;
        ensure!(source["state"] == "ready", "飞牛测试音源未装载");
        let token = f.login("/fnmusic", PASSWORD).await?;
        let search =
            success(f.get("/fnmusic", "/music/api/v1/search/track?q=离线", &token)).await?;
        let guid = search["list"][0]["guid"]
            .as_str()
            .context("飞牛搜索没有曲目 GUID")?;
        let download = format!("/music/api/v1/download/track?guid={guid}");
        let first = f.get("/fnmusic", &download, &token).send().await?;
        let first_status = first.status();
        let first_location = first.headers().get(header::LOCATION).cloned();
        let first_body = first.bytes().await?;
        ensure!(
            first_status == StatusCode::FOUND && first_location.as_ref().is_some_and(|value| value == audio.url.as_str()),
            "默认 redirect 未建立真实下载基线：HTTP {first_status}，Location {first_location:?}，正文 {}",
            String::from_utf8_lossy(&first_body)
        );
        ensure!(first_body.is_empty(), "下载跳转不应携带音频正文");
        let db = Db::open(f.directory.path()).await?;
        for mode in ["redirect", "proxy"] {
            if mode == "proxy" {
                web_success(web(Method::PUT, "/settings").json(&json!({"streamMode":mode})))
                    .await?;
            }
            for mount in ["", "/fnmusic"] {
                let resumed = f
                    .get(mount, &download, &token)
                    .header(header::RANGE, "bytes=10-99")
                    .header(header::IF_RANGE, AUDIO_ETAG)
                    .send()
                    .await?;
                ensure!(
                    resumed.status() == StatusCode::PARTIAL_CONTENT,
                    "{mode} 模式下非零 Range 续传失败：{}",
                    resumed.status()
                );
                ensure!(
                    resumed.headers()[header::CONTENT_RANGE]
                        == format!("bytes 10-99/{}", audio.state.bytes.len()),
                    "飞牛续传范围头错误"
                );
                ensure!(
                    resumed.bytes().await?.as_ref() == &audio.state.bytes[10..100],
                    "飞牛续传字节偏移错误"
                );
                let head = f
                    .request(
                        Method::HEAD,
                        mount,
                        &format!("/music/api/v1/track/stream/{guid}"),
                        &token,
                    )
                    .send()
                    .await?;
                // 宿主在非强制跳转模式下用代理处理 HEAD，以返回真实媒体响应头。
                ensure!(
                    head.status() == StatusCode::OK,
                    "{mode} 模式挂载 {mount:?} 下飞牛流 HEAD 失败：{}，响应头 {:?}",
                    head.status(),
                    head.headers()
                );
                ensure!(
                    head.headers()[header::CONTENT_LENGTH]
                        == audio.state.bytes.len().to_string(),
                    "飞牛 HEAD 没有返回完整媒体长度"
                );
                ensure!(head.bytes().await?.is_empty(), "飞牛 HEAD 必须为空正文");
            }
        }
        ensure!(
            playback_log_count(&db).await? == 0,
            "HEAD 预检或下载写入了播放诊断日志"
        );
        web_success(web(Method::PUT, "/settings").json(&json!({"streamMode":"force_redirect"})))
            .await?;
        let rejected = f
            .get("/fnmusic", &download, &token)
            .header(header::RANGE, "bytes=10-99")
            .header(header::IF_RANGE, AUDIO_ETAG)
            .send()
            .await?;
        ensure!(
            rejected.status() == StatusCode::RANGE_NOT_SATISFIABLE,
            "force_redirect 不得代理非零 Range 续传"
        );
        ensure!(
            rejected.bytes().await?.is_empty(),
            "下载失败必须为空正文，不能让下载器把错误信封当成音频"
        );
        ensure!(
            playback_log_count(&db).await? == 0,
            "被拒绝的续传不应记播放诊断"
        );
        web_success(web(Method::PUT, "/settings").json(&json!({"streamMode":"proxy"}))).await?;
        let stream = f
            .get(
                "/fnmusic",
                &format!("/music/api/v1/track/stream/{guid}"),
                &token,
            )
            .send()
            .await?;
        ensure!(
            stream.status() == StatusCode::OK
                && stream.bytes().await?.as_ref() == audio.state.bytes.as_slice(),
            "正常 GET stream 没有交付音频"
        );
        ensure!(
            playback_log_count(&db).await? == 1,
            "正常 GET stream 必须保留播放诊断记录"
        );
        let captures = audio.state.requests.lock().unwrap();
        ensure!(
            captures.iter().any(|headers| headers
                .get(header::RANGE)
                .is_some_and(|value| value == "bytes=10-99")
                && headers
                    .get(header::IF_RANGE)
                    .is_some_and(|value| value == AUDIO_ETAG)),
            "宿主没有代理真实 If-Range 续传"
        );
        Ok(())
    }
    .await;
    f.host.shutdown().await?;
    result
}

#[tokio::test]
async fn 真实宿主双挂载登录歌单收藏上报历史图片交付与改密即时失效() -> Result<()> {
    let f = Fixture::start().await?;
    let result: Result<()> = async {
        let mut server_id = String::new();
        for mount in ["", "/fnmusic"] {
            let response = f.get(mount, "/trimcon", "").send().await?;
            ensure!(response.status() == StatusCode::OK && response.headers()["cache-control"] == "no-store", "真实 trimcon 不可用");
            let id = response.text().await?;
            ensure!(id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()), "服务器标识不合法");
            if server_id.is_empty() { server_id = id.clone(); }
            ensure!(id == server_id, "双挂载产生不同服务器 GUID");
            ensure!(success(f.get(mount, "/music/api/v1/initialization/state", "")).await?["initialized"] == true, "双挂载初始化失败");
            ensure!(success(f.get(mount, "/music/api/v1/sys/config", "")).await?["serverGUID"] == server_id, "宿主服务器标识没有贯穿协议");
        }
        let token = f.login("/fnmusic", PASSWORD).await?;
        let root_token = f.login("", &hex::encode(Sha256::digest(PASSWORD))).await?;
        for (mount, access) in [("/fnmusic", &token), ("", &root_token)] {
            let user = success(f.get(mount, "/music/api/v1/user/me", access)).await?;
            ensure!(user["name"] == "admin" && user["role"] == "admin", "真实用户角色错误");
        }
        failure(f.post("/fnmusic", "/music/api/v1/playlist/create", &token, json!({"name":"跨站拒绝"})).header("origin", "https://evil.invalid"), StatusCode::FORBIDDEN).await?;
        let search = success(f.get("/fnmusic", "/music/api/v1/search/track?q=离线", &token)
            .header("x-lxsc-request-id", "forged-request-id").header("x-lxsc-origin", "https://evil.invalid").header("x-lxsc-mount", "/forged")).await?;
        ensure!(search["list"].as_array().context("真实搜索缺少曲目")?.len() == 2 && no_private(&search), "离线平台搜索失败或泄漏 extra");
        let track_guid = search["list"][0]["guid"].as_str().context("搜索没有飞牛 GUID")?;
        let second_guid = search["list"][1]["guid"].as_str().context("搜索没有第二首 GUID")?;
        ensure!(track_guid.len() == 32 && second_guid.len() == 32, "平台 ID 没有转换为 GUID");
        // 同一用户不同登录会话也不能复用另一会话的临时搜索曲目授权。
        failure(f.get("", &format!("/music/api/v1/track/metadata?guid={track_guid}"), &root_token), StatusCode::NOT_FOUND).await?;
        let created = success(f.post("/fnmusic", "/music/api/v1/playlist/create", &token, json!({"name":"真实飞牛歌单","userId":999,"public":true}))).await?;
        let playlist_guid = created["guid"].as_str().context("创建没有 GUID")?;
        ensure!(success(f.post("/fnmusic", "/music/api/v1/playlist/add-track", &token, json!({"guid":playlist_guid,"trackGUIDs":[track_guid,second_guid,track_guid]}))).await?["added"] == 2, "真实歌单没有前插去重");
        let tracks = success(f.get("", &format!("/music/api/v1/track/playlist-detail/list?playlistGUID={playlist_guid}"), &root_token)).await?;
        ensure!(tracks["total"] == 2 && tracks["list"][0]["guid"] == track_guid && no_private(&tracks), "持久资料库没有共享给双挂载或顺序错误");
        success(f.post("/fnmusic", "/music/api/v1/favorite-track/create", &token, json!({"trackGUID":track_guid}))).await?;
        let favorites = success(f.get("", "/music/api/v1/favorite-track/list", &root_token)).await?;
        ensure!(favorites["total"] == 1 && favorites["list"][0]["isFavorite"] == true, "真实收藏没有落宿主");
        let report = json!({"sessionKey":"real-fnmusic-listen","durationMs":120000,"events":[{"eventType":"track_play","payload":{"trackGUID":track_guid}}]});
        for _ in 0..2 { success(f.post("/fnmusic", "/music/api/v1/event/report", &token, report.clone())).await?; }
        let history = success(f.get("", "/music/api/v1/play-history/list", &root_token)).await?;
        ensure!(history["total"] == 1 && history["list"][0]["guid"] == track_guid, "真实历史或会话防重失效");
        let uploaded = success(f.request(Method::POST, "/fnmusic", "/music/api/v1/static/cover/playlist", &token)
            .header("origin", &f.root).header("content-type", "image/png").body(picture()?)).await?;
        let cover_guid = uploaded["coverId"].as_str().context("上传没有客户端封面 GUID")?;
        success(f.post("/fnmusic", "/music/api/v1/playlist/edit", &token, json!({"guid":playlist_guid,"name":"真实飞牛改名","coverId":cover_guid}))).await?;
        ensure!(success(f.get("", &format!("/music/api/v1/playlist/detail?guid={playlist_guid}"), &root_token)).await?["coverId"] == cover_guid, "上传封面没有关联歌单");
        for (mount, path) in [("/fnmusic", "/music/static/cover"), ("", "/music/api/v1/static/cover")] {
            let response = f.get(mount, path, &token).query(&[("coverId", cover_guid), ("size", "100")]).send().await?;
            ensure!(response.status() == StatusCode::OK && response.headers()["content-type"] == "image/png", "真实宿主没有执行图片交付");
            ensure!(!response.headers().keys().any(|name| name.as_str().starts_with("x-lxsc-")), "内部交付指令泄漏到客户端");
            let decoded = image::load_from_memory(&response.bytes().await?)?;
            ensure!(decoded.width() == 120 && decoded.height() == 90, "真实封面没有按飞牛三档尺寸缩放");
        }
        let db = Db::open(f.directory.path()).await?;
        let stable = server_id.clone();
        db.main_read(move |tx| {
            let (owner, public, count): (i64, bool, i64) = tx.query_row("SELECT user_id,public,(SELECT count(*) FROM playlist_tracks WHERE playlist_id=playlists.id) FROM playlists WHERE name='真实飞牛改名'", [], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)))?;
            ensure!(owner == 1 && !public && count == 2, "宿主事务接受了伪造身份或遗漏曲目");
            ensure!(tx.query_row("SELECT value FROM meta WHERE key='serverId'", [], |row| row.get::<_, String>(0))? == stable, "trimcon 不是宿主持久服务器标识");
            Ok(())
        }).await?;
        drop(db);
        let response = f.client.post(format!("{}/web/api/auth/login", f.root)).header("origin", &f.root)
            .json(&json!({"username":"admin","password":PASSWORD})).send().await?;
        ensure!(response.status() == StatusCode::OK, "真实网页登录失败");
        let cookie = response.headers()["set-cookie"].to_str()?.split(';').next().context("网页 Cookie 缺失")?.to_owned();
        let stats = web_success(f.client.get(format!("{}/web/api/stats?range=all", f.root)).header("cookie", &cookie)).await?;
        ensure!(stats["plays"] == 1 && stats["clientMs"] == 120000 && stats["webMs"] == 0, "客户端上报没有形成真实宿主统计");
        web_success(f.client.put(format!("{}/web/api/auth/password", f.root)).header("cookie", &cookie)
            .header("origin", &f.root).header("sec-fetch-site", "same-origin").json(&json!({"currentPassword":PASSWORD,"newPassword":NEXT_PASSWORD}))).await?;
        for (mount, old_token) in [("/fnmusic", &token), ("", &root_token)] {
            failure(f.get(mount, "/music/api/v1/user/me", old_token), StatusCode::UNAUTHORIZED).await?;
            failure(f.post(mount, "/music/api/v1/favorite-track/create", old_token, json!({"trackGUID":track_guid})), StatusCode::UNAUTHORIZED).await?;
        }
        let next = f.login("/fnmusic", NEXT_PASSWORD).await?;
        success(f.get("/fnmusic", "/music/api/v1/user/me", &next)).await?;
        success(f.post("/fnmusic", "/music/api/v1/user/logout", &next, json!({}))).await?;
        failure(f.get("/fnmusic", "/music/api/v1/user/me", &next), StatusCode::UNAUTHORIZED).await?;
        Ok(())
    }.await;
    let shutdown = f.host.shutdown().await;
    result?;
    shutdown?;
    Ok(())
}
