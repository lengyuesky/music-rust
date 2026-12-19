#![cfg(target_os = "linux")]

//! 真实宿主 + H3 平台/服务 + H7 封面服务的跨领域联调；全部图片由本地代理合成。

use std::{
    env, fs, io,
    io::Cursor,
    net::Ipv4Addr,
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use lxsc_host::{Host, config::Config, plugins::supervisor::PluginState};
use lxsc_proto::{LINUX_AMD64, LINUX_ARM64, Manifest, Settings, header as protocol_header};
use reqwest::{Client, Method, StatusCode, header, redirect::Policy};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    task::{JoinHandle, JoinSet},
    time::{sleep, timeout},
};

const PASSWORD: &str = "h137-integration-admin-password";
const PLATFORM: &str = "fixture-catalog-platform";
const CATALOG_SERVICE: &str = "fixture-catalog-service";
const COVER_SERVICE: &str = "fixture-cover-service";

fn stage(data_dir: &Path, raw: &str, binary: &str) -> Result<()> {
    let mut manifest: Manifest = serde_json::from_str(raw)?;
    manifest.version = env!("CARGO_PKG_VERSION").into();
    manifest.validate()?;
    let target = match env::consts::ARCH {
        "x86_64" => LINUX_AMD64,
        "aarch64" => LINUX_ARM64,
        other => anyhow::bail!("缺少 {other} 的联调插件"),
    };
    let directory = data_dir
        .join("plugins")
        .join(manifest.kind.directory())
        .join(&manifest.id);
    let entry = directory.join(&manifest.entry[target]);
    fs::create_dir_all(entry.parent().context("插件入口没有父目录")?)?;
    fs::copy(binary, &entry)?;
    fs::set_permissions(&entry, fs::Permissions::from_mode(0o755))?;
    fs::write(
        directory.join("plugin.json"),
        serde_json::to_vec(&manifest)?,
    )?;
    Ok(())
}

fn picture(color: [u8; 4]) -> Vec<u8> {
    let mut output = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(RgbaImage::from_pixel(12, 8, Rgba(color)))
        .write_to(&mut output, ImageFormat::Png)
        .unwrap();
    output.into_inner()
}

#[derive(Clone)]
struct Fetch {
    target: String,
    path: String,
    head: String,
}

struct LocalProxy {
    url: String,
    requests: Arc<Mutex<Vec<Fetch>>>,
    task: JoinHandle<()>,
}

impl Drop for LocalProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn read_head(io: &mut BufReader<TcpStream>) -> io::Result<String> {
    let mut head = String::new();
    loop {
        let mut line = String::new();
        if io.read_line(&mut line).await? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        head.push_str(&line);
        if line == "\r\n" {
            return Ok(head);
        }
    }
}

async fn proxy() -> Result<LocalProxy> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let url = format!("http://{}", listener.local_addr()?);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    let task = tokio::spawn(async move {
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let (stream, _) = accepted.unwrap();
                    let recorded = recorded.clone();
                    connections.spawn(async move {
                        let result: io::Result<()> = async {
                            let mut io = BufReader::new(stream);
                            let connect = read_head(&mut io).await?;
                            let target = connect.lines().next().unwrap().split_whitespace().nth(1).unwrap().to_owned();
                            io.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").await?;
                            let head = read_head(&mut io).await?;
                            let path = head.lines().next().unwrap().split_whitespace().nth(1).unwrap().to_owned();
                            recorded.lock().unwrap().push(Fetch { target, path: path.clone(), head });
                            let (status, content_type, data) = match path.as_str() {
                                "/platform-cover" => (200, "image/png", picture([40, 80, 120, 255])),
                                "/unavailable" => (502, "text/plain", Vec::new()),
                                "/fallback?track=tr-fa-song-2" => (200, "application/json", br#"{"data":{"url":"http://1.1.1.1/fallback-image"}}"#.to_vec()),
                                "/fallback-image" => (200, "image/png", picture([18, 130, 55, 255])),
                                _ => (404, "text/plain", Vec::new()),
                            };
                            io.write_all(format!(
                                "HTTP/1.1 {status} OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\r\n", data.len()
                            ).as_bytes()).await?;
                            io.write_all(&data).await?;
                            Ok(())
                        }.await;
                        let _ = result;
                    });
                }
                Some(result) = connections.join_next(), if !connections.is_empty() => {
                    result.unwrap();
                }
            }
        }
    });
    Ok(LocalProxy {
        url,
        requests,
        task,
    })
}

async fn login(client: &Client, base: &str) -> Result<String> {
    let response = client
        .post(format!("{base}/web/api/auth/login"))
        .header(header::ORIGIN, base)
        .json(&json!({"username":"admin", "password":PASSWORD}))
        .send()
        .await?;
    ensure!(response.status() == StatusCode::OK, "联调管理员登录失败");
    Ok(response
        .headers()
        .get(header::SET_COOKIE)
        .context("没有会话 Cookie")?
        .to_str()?
        .split(';')
        .next()
        .context("会话 Cookie 为空")?
        .to_owned())
}

async fn settings(client: &Client, base: &str, cookie: &str, patch: Value) -> Result<Value> {
    let response = client
        .put(format!("{base}/web/api/settings"))
        .header(header::ORIGIN, base)
        .header(header::COOKIE, cookie)
        .json(&patch)
        .send()
        .await?;
    let status = response.status();
    let value: Value = response.json().await?;
    ensure!(
        status == StatusCode::OK,
        "联调设置写入失败：{status} {value}"
    );
    Ok(value)
}

async fn catalog(
    client: &Client,
    base: &str,
    operation: &str,
    request: Value,
) -> Result<(StatusCode, Value)> {
    let response = client
        .post(format!("{base}/catalog-test/rest/catalog/{operation}"))
        .json(&request)
        .send()
        .await?;
    Ok((response.status(), response.json().await?))
}

async fn success(client: &Client, base: &str, operation: &str, request: Value) -> Result<Value> {
    let (status, value) = catalog(client, base, operation, request).await?;
    ensure!(
        status == StatusCode::OK,
        "联调曲库能力 {operation} 失败：{status} {value}"
    );
    Ok(value)
}

async fn pic_calls(client: &Client, base: &str, nonce: &str) -> Result<u64> {
    let response = success(client, base, "artist", json!({
        "artist":{"platform":"fa", "id":nonce, "name":"调用计数", "avatar":null, "albumCount":null}
    })).await?;
    let counts: Value = serde_json::from_str(
        response["description"]
            .as_str()
            .context("没有平台调用计数")?,
    )?;
    Ok(counts["fa/pic"].as_u64().unwrap_or(0))
}

#[tokio::test]
async fn 真实宿主设置联动曲库并经平台_pic_准备交付和自定义回落封面() -> Result<()> {
    let directory = tempfile::Builder::new()
        .prefix("lxsc-i137-")
        .tempdir_in("/tmp")?;
    stage(
        directory.path(),
        include_str!("../catalog/platform.json"),
        env!("CARGO_BIN_EXE_fixture-catalog-platform"),
    )?;
    stage(
        directory.path(),
        include_str!("../catalog/service.json"),
        env!("CARGO_BIN_EXE_fixture-catalog-service"),
    )?;
    stage(
        directory.path(),
        include_str!("../cover-service/plugin.json"),
        env!("CARGO_BIN_EXE_fixture-cover-service"),
    )?;
    let proxy = proxy().await?;
    let host = Host::start(Config {
        data_dir: directory.path().to_owned(),
        listen: "127.0.0.1:0".into(),
        admin_password: PASSWORD.into(),
        proxy: Some(proxy.url.clone()),
        ..Config::default()
    })
    .await?;
    let result: Result<()> = async {
        timeout(Duration::from_secs(15), async {
            loop {
                if [PLATFORM, CATALOG_SERVICE, COVER_SERVICE].iter().all(|id| {
                    host.supervisor().status(id).is_some_and(|status| status.state == PluginState::Ready)
                }) { break; }
                sleep(Duration::from_millis(20)).await;
            }
        }).await.context("联调插件未全部就绪")?;
        let client = Client::builder().no_proxy().redirect(Policy::none()).timeout(Duration::from_secs(15)).build()?;
        let base = format!("http://{}", host.local_addr());
        let cookie = login(&client, &base).await?;
        let initial: Value = client.get(format!("{base}/web/api/settings")).header(header::COOKIE, &cookie).send().await?.json().await?;
        ensure!(initial["configured"] == json!([]), "新库不应把默认列表标成显式配置");
        ensure!(initial["searchPlatforms"].as_array().unwrap().iter().map(|v| v["id"].as_str().unwrap()).collect::<Vec<_>>() == ["fa", "fb", "fc"], "未配置时没有追加自定义平台");
        let configured = settings(&client, &base, &cookie, json!({
            "searchLimit":1, "searchSources":["fb","fa"], "boardSources":["fa"], "showBoards":false,
            "customLyricsURL":"http://1.1.1.1/lyrics?title={title}", "customCoverURL":"", "coverMode":"redirect"
        })).await?;
        ensure!(configured["searchPlatforms"].as_array().unwrap().iter().map(|v| v["id"].as_str().unwrap()).collect::<Vec<_>>() == ["fb", "fa"], "显式平台子集或顺序没有立即生效");
        let search = success(&client, &base, "search/tracks", json!({"query":"跨领域页长", "page":1, "limit":0})).await?;
        // 宿主搜索能力返回 items/failed，分页信号只属于平台 Page。
        ensure!(search["items"].as_array().unwrap().len() == 2 && search["items"][0]["platform"] == "fb" && search["items"][1]["platform"] == "fa", "H3 没有立即读取新 searchLimit/searchSources：{search}");
        ensure!(success(&client, &base, "boards", json!({})).await?["items"] == json!([]), "showBoards=false 未关闭曲库榜单");
        settings(&client, &base, &cookie, json!({"showBoards":true})).await?;
        let boards = success(&client, &base, "boards", json!({})).await?;
        ensure!(boards["items"].as_array().unwrap().len() == 3 && boards["items"].as_array().unwrap().iter().all(|v| v["platform"] == "fa"), "boardSources 未限制到 fa：{boards}");
        settings(&client, &base, &cookie, json!({"boardSources":[], "searchSources":[]})).await?;
        ensure!(success(&client, &base, "boards", json!({})).await?["items"] == json!([]), "显式空 boardSources 被重新追加平台");
        let (status, disabled) = catalog(&client, &base, "search/tracks", json!({"query":"已关闭搜索", "page":1, "limit":0})).await?;
        ensure!(status == StatusCode::SERVICE_UNAVAILABLE && disabled["error"]["code"] == "unavailable", "显式空 searchSources 被重新追加平台：{disabled}");
        host.supervisor().set_settings(PLATFORM, serde_json::from_value::<Settings>(json!({"picURL":"http://1.1.1.1/platform-cover"}))?).await?;
        let track = success(&client, &base, "track", json!({"id":"tr-fa-song-1", "localOnly":false})).await?;
        ensure!(track["track"]["id"] == "tr-fa-song-1" && track["track"]["cover"].is_null(), "联调曲目应没有本地 cover：{track}");
        let cover_url = format!("{base}/coverdemo/rest/cover");
        let target = json!({"userId":1, "target":{"trackId":"tr-fa-song-1"}, "size":4});
        let redirect = client.get(&cover_url).header(protocol_header::REQUEST_ID, "forged-id").json(&target).send().await?;
        ensure!(redirect.status() == StatusCode::FOUND && redirect.headers()[header::LOCATION] == "http://1.1.1.1/platform-cover", "H7 没有经 H3 平台 pic 解析并交付跳转");
        ensure!(!redirect.headers().keys().any(|name| name.as_str().starts_with("x-lxsc-")), "封面内部交付头泄漏给客户端");
        ensure!(proxy.requests.lock().unwrap().is_empty(), "redirect 模式不应抓取平台图片");
        ensure!(pic_calls(&client, &base, "cover-before-proxy").await? == 1, "平台 pic 未被调用或被重复调用");
        settings(&client, &base, &cookie, json!({"coverMode":"proxy", "networkAllowPrivate":true})).await?;
        for _ in 0..2 {
            let image = client.get(&cover_url).header(header::AUTHORIZATION, "client-private").header(header::RANGE, "bytes=10-").json(&target).send().await?;
            ensure!(image.status() == StatusCode::OK && image.headers()[header::CONTENT_TYPE] == "image/png", "proxy 模式未立即交付平台图片");
            ensure!(image::load_from_memory(&image.bytes().await?)?.width() == 4, "平台图片未按 prepare 尺寸缩放");
        }
        ensure!(proxy.requests.lock().unwrap().len() == 1, "封面磁盘/在途缓存未复用首选图片");
        settings(&client, &base, &cookie, json!({"coverMode":"redirect", "networkAllowPrivate":false})).await?;
        let redirect = client.request(Method::HEAD, &cover_url).json(&target).send().await?;
        ensure!(redirect.status() == StatusCode::FOUND && redirect.bytes().await?.is_empty(), "封面模式切回 redirect 未立即生效");
        ensure!(proxy.requests.lock().unwrap().len() == 1, "HEAD 跳转不应再次抓取图片");
        host.supervisor().set_settings(PLATFORM, serde_json::from_value::<Settings>(json!({"picURL":"http://1.1.1.1/unavailable"}))?).await?;
        settings(&client, &base, &cookie, json!({"coverMode":"proxy", "customCoverURL":"http://1.1.1.1/fallback?track={trackId}"})).await?;
        let fallback = client.get(&cover_url).json(&json!({"userId":1,"target":{"trackId":"tr-fa-song-2"},"size":5})).send().await?;
        ensure!(fallback.status() == StatusCode::OK && fallback.headers()[header::CACHE_CONTROL] == "private, max-age=900", "首选失败后未交付真实回落图片");
        let image = image::load_from_memory(&fallback.bytes().await?)?.to_rgba8();
        ensure!(image.width() == 5 && image.get_pixel(0, 0).0 == [18, 130, 55, 255], "回落图片或尺寸错误");
        ensure!(pic_calls(&client, &base, "cover-after-fallback").await? == 2, "第二首曲目未经过 H3 平台 pic 或重复解析");
        let requests = proxy.requests.lock().unwrap().clone();
        ensure!(requests.iter().map(|r| r.path.as_str()).collect::<Vec<_>>() == ["/platform-cover", "/unavailable", "/fallback?track=tr-fa-song-2", "/fallback-image"], "首选/已展开回落/引用图片顺序错误");
        ensure!(requests.iter().all(|r| r.target == "1.1.1.1:80"), "受限出站没有固定合成公网数字地址");
        ensure!(requests.iter().all(|r| { let head = r.head.to_ascii_lowercase(); !head.contains("authorization:") && !head.contains("cookie:") && !head.contains("range:") }), "客户端私有头被透传到图片上游");
        Ok(())
    }.await;
    let shutdown = host.shutdown().await;
    result?;
    shutdown
}
