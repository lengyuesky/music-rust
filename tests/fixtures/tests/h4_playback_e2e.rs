#![cfg(target_os = "linux")]

//! 所有上游都在本地：真实宿主、官方音源库、独立平台/服务进程和真实 FFmpeg 共同验证 H4。

use std::{
    env, fs, io,
    net::Ipv4Addr,
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use lxsc_host::{Host, config::Config, db::Db, plugins::supervisor::PluginState};
use lxsc_proto::{LINUX_AMD64, LINUX_ARM64, Manifest};
use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use reqwest::{Client, Method, StatusCode, header};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    process::Command,
    task::{JoinHandle, JoinSet},
    time::{sleep, timeout},
};

const PASSWORD: &str = "h4-local-admin-password";
const ETAG: &str = "\"h4-resource\"";

#[derive(Clone)]
struct Fetch {
    path: String,
    head: String,
}
struct Upstream {
    url: String,
    audio: Vec<u8>,
    requests: Arc<Mutex<Vec<Fetch>>>,
    task: JoinHandle<()>,
}
impl Drop for Upstream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn upstream() -> Result<Upstream> {
    let generated = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=44100:cl=stereo",
            "-t",
            "1",
            "-threads",
            "1",
            "-c:a",
            "libmp3lame",
            "-b:a",
            "128k",
            "-f",
            "mp3",
            "pipe:1",
        ])
        .output()
        .await?;
    ensure!(generated.status.success(), "无法生成离线 MP3 夹具");
    let audio = generated.stdout;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let url = format!("http://{}", listener.local_addr()?);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let captured = requests.clone();
    let bytes = audio.clone();
    let base = url.clone();
    let task = tokio::spawn(async move {
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let (stream, _) = accepted.unwrap();
                    let requests = captured.clone();
                    let audio = bytes.clone();
                    let base = base.clone();
                    connections.spawn(async move {
                        let result: io::Result<()> = async {
                            let mut io = BufReader::new(stream);
                            let mut head = String::new();
                            loop {
                                let mut line = String::new();
                                if io.read_line(&mut line).await? == 0 { return Ok(()); }
                                head.push_str(&line);
                                if line == "\r\n" { break; }
                            }
                            let path = head.lines().next().unwrap().split_whitespace().nth(1).unwrap().to_owned();
                            requests.lock().unwrap().push(Fetch { path: path.clone(), head: head.clone() });
                            let path_only = path.split('?').next().unwrap();
                            let bad = path_only == "/audio/wy/cross" || path_only.ends_with("/fallback") && !path_only.contains("/chksz/");
                            let (data, content_type) = if path_only.starts_with("/api/") {
                                let query = reqwest::Url::parse(&format!("{base}{path}")).unwrap();
                                assert!(query.query_pairs().any(|(key,value)| key == "apikey" && value == "local-test-api-key"));
                                let id = query.query_pairs().find(|(key,_)| key == "id" || key == "mid").unwrap().1.into_owned();
                                (serde_json::to_vec(&json!({"code":200,"data":{"url":format!("{base}/audio/chksz/{id}"),"level":"exhigh"},"url":format!("{base}/audio/chksz/{id}"),"bitrate":"320k"})).unwrap(), "application/json")
                            } else if bad {
                                (b"<html>not audio</html>".to_vec(), "text/html")
                            } else {
                                (audio, "audio/mpeg")
                            };
                            let range = head.lines().find_map(|line| line.strip_prefix("range: ").or_else(||line.strip_prefix("Range: ")));
                            let selected = range.and_then(|raw|raw.strip_prefix("bytes=")).and_then(|raw|raw.split_once('-')).and_then(|(start,end)|Some((start.parse::<usize>().ok()?, end.parse::<usize>().ok().unwrap_or(data.len().saturating_sub(1)))));
                            let valid = !head.lines().any(|line|line.to_ascii_lowercase().starts_with("if-range:") && !line.contains(ETAG));
                            let (status, body, extra) = match selected.filter(|_|valid && content_type == "audio/mpeg") {
                                Some((start, end)) if start < data.len() => {
                                    let end = end.min(data.len()-1);
                                    (206, data[start..=end].to_vec(), format!("Content-Range: bytes {start}-{end}/{}\r\n", data.len()))
                                }
                                Some(_) => (416, Vec::new(), format!("Content-Range: bytes */{}\r\n",data.len())),
                                None => (200, data, String::new()),
                            };
                            io.write_all(format!("HTTP/1.1 {status} OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nETag: {ETAG}\r\nLast-Modified: Wed, 02 Dec 2026 00:00:00 GMT\r\nAccept-Ranges: bytes\r\nConnection: close\r\n{extra}\r\n",body.len()).as_bytes()).await?;
                            io.write_all(&body).await?;
                            Ok(())
                        }.await;
                        let _ = result; // 前缀验证有意提前关闭连接。
                    });
                }
                Some(result) = connections.join_next(), if !connections.is_empty() => { result.unwrap(); }
            }
        }
    });
    Ok(Upstream {
        url,
        audio,
        requests,
        task,
    })
}

fn stage(data: &Path, raw: Value, binary: &str) -> Result<()> {
    let mut manifest: Manifest = serde_json::from_value(raw)?;
    manifest.version = env!("CARGO_PKG_VERSION").into();
    manifest.validate()?;
    let target = match env::consts::ARCH {
        "x86_64" => LINUX_AMD64,
        "aarch64" => LINUX_ARM64,
        _ => anyhow::bail!("缺少 H4 夹具架构"),
    };
    let directory = data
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

fn stage_plugins(data: &Path, base: &str) -> Result<()> {
    stage(
        data,
        serde_json::from_str(include_str!("../../../plugins/sources/lx/plugin.json"))?,
        env!("CARGO_BIN_EXE_fixture-h4-source"),
    )?;
    stage(
        data,
        serde_json::from_str(include_str!("../../../plugins/sources/chksz/plugin.json"))?,
        env!("CARGO_BIN_EXE_fixture-h4-source"),
    )?;
    fs::write(data.join("plugins/sources/chksz/h4-upstream.txt"), base)?;
    let entry = json!({"linux-amd64":"bin/fixture","linux-arm64":"bin/fixture"});
    stage(
        data,
        json!({"id":"fixture-h4-platform","name":"H4 测试平台","description":"离线播放平台夹具","version":"0.1.0","kind":"platform","protocol":1,"entry":entry,"settings":[],"platform":{"platforms":[{"id":"wy","name":"测试 WY","capabilities":["track","search.tracks","lyric","pic"]},{"id":"tx","name":"测试 TX","capabilities":["track","search.tracks","lyric","pic"]}]}}),
        env!("CARGO_BIN_EXE_fixture-h4-platform"),
    )?;
    stage(
        data,
        json!({"id":"fixture-h4-service","name":"H4 测试服务","description":"离线播放服务夹具","version":"0.1.0","kind":"service","protocol":1,"entry":entry,"settings":[],"service":{"segment":"h4demo","rootPaths":["/rest/h4"],"label":"H4 测试服务"}}),
        env!("CARGO_BIN_EXE_fixture-h4-service"),
    )
}

fn request(key: &str, delivery: &str, record: bool) -> Value {
    json!({"userId":1,"trackId":format!("tr-wy-{key}"),"quality":"320k","delivery":delivery,"purpose":"stream","record":record,"client":{"name":"H4 离线测试"}})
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
        .header(header::COOKIE, cookie)
        .header(header::ORIGIN, base);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await?;
    let status = response.status();
    let value: Value = response.json().await?;
    ensure!(status.is_success(), "H4 网页请求失败：{status} {value}");
    Ok(value)
}

async fn ready(host: &Host) -> Result<()> {
    timeout(Duration::from_secs(15), async {
        loop {
            if ["lx", "chksz", "fixture-h4-platform", "fixture-h4-service"]
                .iter()
                .all(|id| {
                    host.supervisor()
                        .status(id)
                        .is_some_and(|status| status.state == PluginState::Ready)
                })
            {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn 真实插件链路完成跳转代理换平台兜底重启与音源元数据回落() -> Result<()> {
    let upstream = upstream().await?;
    let directory = tempfile::Builder::new()
        .prefix("h4-e2e-")
        .tempdir_in("/tmp")?;
    stage_plugins(directory.path(), &upstream.url)?;
    let host = Host::start(Config {
        data_dir: directory.path().to_owned(),
        listen: "127.0.0.1:0".into(),
        admin_password: PASSWORD.into(),
        ..Config::default()
    })
    .await?;
    ready(&host).await?;
    let base = format!("http://{}", host.local_addr());
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(35))
        .build()?;
    let login = client
        .post(format!("{base}/web/api/auth/login"))
        .header(header::ORIGIN, &base)
        .json(&json!({"username":"admin","password":PASSWORD}))
        .send()
        .await?;
    ensure!(login.status() == StatusCode::OK, "H4 管理员登录失败");
    let cookie = login
        .headers()
        .get(header::SET_COOKIE)
        .context("登录没有 Cookie")?
        .to_str()?
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    web(&client,&base,&cookie,Method::PUT,"/settings",Some(json!({"networkAllowPrivate":true,"sourceConcurrency":2,"sourceSelection":"quality","searchSources":["wy","tx"],"urlCacheTTL":86400}))).await?;
    let list = timeout(Duration::from_secs(5), async {
        loop {
            let list = web(&client, &base, &cookie, Method::GET, "/sources", None).await?;
            if list["items"].as_array().unwrap().iter().any(|plugin| {
                plugin["id"] == "chksz" && !plugin["instances"].as_array().unwrap().is_empty()
            }) {
                break Ok::<_, anyhow::Error>(list);
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await??;
    let chksz = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|plugin| plugin["id"] == "chksz")
        .unwrap()["instances"][0]["id"]
        .as_str()
        .unwrap();
    assert_eq!(
        list["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|plugin| plugin["id"] == "chksz")
            .unwrap()["instances"][0]["state"],
        "unconfigured"
    );
    let fallback = web(
        &client,
        &base,
        &cookie,
        Method::PATCH,
        &format!("/sources/instances/{chksz}"),
        Some(json!({
            "fields":{"apiKey":"local-test-api-key"},
            "dispatch":{"default":{"role":"fallback"},"tx":{"role":"fallback"}}
        })),
    )
    .await?;
    assert_eq!(fallback["fields"]["apiKey"]["isSet"], true);
    let script = format!(
        r#"
        lx.on('request', ({{source, action, info}}) => {{
            if (action === 'lyric') return {{lyric: '[00:00.00]音源回落歌词'}};
            if (action === 'pic') return '{}/cover';
            return '{}/audio/' + source + '/' + info.musicInfo.mode;
        }});
        lx.send('inited', {{sources: {{wy: {{actions:['musicUrl','lyric','pic'],qualitys:['320k']}},tx: {{actions:['musicUrl','lyric','pic'],qualitys:['320k']}}}}}});
    "#,
        upstream.url, upstream.url
    );
    let source = web(
        &client,
        &base,
        &cookie,
        Method::POST,
        "/sources/instances",
        Some(json!({"pluginId":"lx","name":"离线洛雪脚本","payloadB64":STANDARD.encode(script)})),
    )
    .await?;
    assert_eq!(source["state"], "ready");
    let source_id = source["id"].as_str().unwrap();
    let stream = format!("{base}/h4demo/rest/h4/stream");
    let prepare = format!("{base}/h4demo/rest/h4/prepare");
    let first = client
        .get(&stream)
        .header("x-lxsc-request-id", "forged")
        .json(&request("home", "auto", true))
        .send()
        .await?;
    assert_eq!(first.status(), StatusCode::FOUND);
    assert_eq!(
        first.headers()[header::LOCATION],
        format!("{}/audio/wy/home", upstream.url)
    );
    assert_eq!(
        first.headers()[header::CONTENT_DISPOSITION],
        "attachment; filename=fixture.mp3"
    );
    assert!(
        !first
            .headers()
            .keys()
            .any(|name| name.as_str().starts_with("x-lxsc-"))
    );
    let prepared: Value = client
        .get(&prepare)
        .json(&request("home", "proxy", false))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(prepared["media"]["length"], upstream.audio.len());
    assert_eq!(prepared["media"]["etag"], ETAG);
    assert_eq!(prepared["media"]["contentType"], "audio/mpeg");
    let proxy = client
        .get(&stream)
        .header(header::AUTHORIZATION, "client-owned")
        .header(header::COOKIE, "client-owned-cookie")
        .json(&request("home", "proxy", true))
        .send()
        .await?;
    assert_eq!(proxy.status(), StatusCode::OK);
    assert_eq!(proxy.bytes().await?.as_ref(), upstream.audio);
    let head = client
        .request(Method::HEAD, &stream)
        .json(&request("home", "auto", false))
        .send()
        .await?;
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(
        head.headers()[header::CONTENT_LENGTH],
        upstream.audio.len().to_string()
    );
    assert!(head.bytes().await?.is_empty());
    let again: Value = client
        .get(&prepare)
        .json(&request("home", "proxy", false))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(prepared["media"]["digest"], again["media"]["digest"]);
    let mut download = request("home", "proxy", true);
    download["purpose"] = json!("download");
    download["ifRange"] = json!(ETAG);
    let range = client
        .get(&stream)
        .header(header::RANGE, "bytes=10-99")
        .header(header::IF_RANGE, "\"stale\"")
        .json(&download)
        .send()
        .await?;
    assert_eq!(range.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        range.headers()[header::CONTENT_RANGE],
        format!("bytes 10-99/{}", upstream.audio.len())
    );
    assert_eq!(range.bytes().await?.as_ref(), &upstream.audio[10..100]);
    download["ifRange"] = Value::Null;
    let invalid = client
        .get(&stream)
        .header(header::RANGE, "bytes=10-")
        .json(&download)
        .send()
        .await?;
    assert_eq!(invalid.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    let cross: Value = client
        .get(&prepare)
        .json(&request("cross", "auto", false))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(cross["track"]["platform"], "tx");
    let cross_delivery = client
        .get(&stream)
        .json(&request("cross", "proxy", true))
        .send()
        .await?;
    assert_eq!(cross_delivery.status(), StatusCode::OK);
    assert_eq!(cross_delivery.bytes().await?.as_ref(), upstream.audio);
    web(
        &client,
        &base,
        &cookie,
        Method::POST,
        &format!("/sources/instances/{source_id}/reset-schedule"),
        Some(json!({})),
    )
    .await?;
    let fallback_delivery = client
        .get(&stream)
        .json(&request("fallback", "proxy", true))
        .send()
        .await?;
    assert_eq!(fallback_delivery.status(), StatusCode::OK);
    assert_eq!(fallback_delivery.bytes().await?.as_ref(), upstream.audio);
    assert!(
        upstream
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.path.starts_with("/api/163_music?"))
    );
    let fallback_state = web(
        &client,
        &base,
        &cookie,
        Method::GET,
        &format!("/sources/instances/{chksz}"),
        None,
    )
    .await?;
    assert!(fallback_state["schedule"].as_array().unwrap().is_empty());
    let lyric: Value = client
        .get(format!("{base}/h4demo/rest/h4/lyric"))
        .json(&json!({"trackId":"tr-wy-metadata"}))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(lyric["lyric"], "[00:00.00]音源回落歌词");
    let cover = client
        .get(format!("{base}/h4demo/rest/h4/cover"))
        .json(&json!({"userId":1,"target":{"trackId":"tr-wy-metadata"}}))
        .send()
        .await?;
    assert!(cover.status().is_success() || cover.status() == StatusCode::FOUND);
    let statistics = web(
        &client,
        &base,
        &cookie,
        Method::GET,
        &format!("/sources/instances/{source_id}/statistics"),
        None,
    )
    .await?;
    assert!(
        statistics["groups"]
            .as_array()
            .unwrap()
            .iter()
            .any(|group| group["action"] == "lyric" && group["success"].as_u64().unwrap() > 0)
    );
    assert!(
        statistics["groups"]
            .as_array()
            .unwrap()
            .iter()
            .any(|group| group["action"] == "pic" && group["success"].as_u64().unwrap() > 0)
    );
    let old = web(
        &client,
        &base,
        &cookie,
        Method::GET,
        &format!("/sources/instances/{source_id}"),
        None,
    )
    .await?;
    let generation = host.supervisor().generation("lx").unwrap();
    let mut events = host.supervisor().subscribe_events();
    let pid = host.supervisor().status("lx").unwrap().pid.unwrap();
    kill(Pid::from_raw(i32::try_from(pid)?), Signal::SIGKILL)?;
    timeout(Duration::from_secs(15), async {
        loop {
            if host
                .supervisor()
                .status("lx")
                .is_some_and(|status| status.state == PluginState::Ready && status.pid != Some(pid))
            {
                let new = web(
                    &client,
                    &base,
                    &cookie,
                    Method::GET,
                    &format!("/sources/instances/{source_id}"),
                    None,
                )
                .await?;
                if new["state"] == "ready" && new["updatedAt"].as_i64() > old["updatedAt"].as_i64()
                {
                    assert_eq!(new["fingerprint"], old["fingerprint"]);
                    break Ok::<_, anyhow::Error>(());
                }
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await??;
    let restarted = client
        .get(&stream)
        .json(&request("restart", "proxy", true))
        .send()
        .await?;
    assert_eq!(restarted.status(), StatusCode::OK);
    assert_eq!(restarted.bytes().await?.as_ref(), upstream.audio);
    assert_ne!(host.supervisor().generation("lx"), Some(generation));
    let unbound = client
        .get(format!("{base}/h4demo/rest/h4/unbound"))
        .json(&request("home", "auto", false))
        .send()
        .await?;
    assert_eq!(unbound.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        unbound.json::<Value>().await?["error"]["code"],
        "bad_request"
    );
    let logs = web(&client, &base, &cookie, Method::GET, "/playback/logs", None).await?;
    assert!(
        logs["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|log| log["trackId"] == "tr-wy-fallback" && log["instanceId"] == chksz)
    );
    let requests = upstream.requests.lock().unwrap().clone();
    assert!(
        requests
            .iter()
            .filter(|request| request.path.starts_with("/audio/"))
            .all(|request| {
                let head = request.head.to_ascii_lowercase();
                !head.contains("authorization:")
                    && !head.contains("cookie:")
                    && !head.contains("x-lxsc-")
            })
    );
    assert!(requests.iter().any(|request| request.path == "/cover")); // 开启 networkAllowPrivate 后，H7 应抓取音源返回的私网封面。
    host.supervisor().disable("lx").await?;
    timeout(Duration::from_secs(5), async {
        loop {
            let instance = web(
                &client,
                &base,
                &cookie,
                Method::GET,
                &format!("/sources/instances/{source_id}"),
                None,
            )
            .await?;
            if instance["state"] == "waiting_plugin" {
                break Ok::<_, anyhow::Error>(());
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await??;
    host.supervisor().enable("lx").await?;
    ready(&host).await?;
    timeout(Duration::from_secs(5), async {
        loop {
            let instance = web(
                &client,
                &base,
                &cookie,
                Method::GET,
                &format!("/sources/instances/{source_id}"),
                None,
            )
            .await?;
            if instance["state"] == "ready" {
                break Ok::<_, anyhow::Error>(());
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await??;
    host.supervisor().remove("lx").await?;
    assert!(host.supervisor().manifest("lx").is_none());
    assert!(host.supervisor().generation("lx").is_none());
    let mut states = Vec::new();
    while let Ok(event) = events.try_recv() {
        if event.id == "lx" {
            states.push(event.state);
        }
    }
    for expected in [
        PluginState::Stopping,
        PluginState::Disabled,
        PluginState::Ready,
        PluginState::Removed,
    ] {
        assert!(states.contains(&expected));
    }
    let db = Db::open(directory.path()).await?;
    let stored: i64 = db
        .main_read(|connection| {
            Ok(
                connection.query_row("SELECT COUNT(*) FROM plugins WHERE id='lx'", [], |row| {
                    row.get(0)
                })?,
            )
        })
        .await?;
    assert_eq!(stored, 1); // Supervisor.remove 不替 H2 删除库或目录。
    db.main_write(|connection| {
        connection.execute("DELETE FROM plugins WHERE id='lx'", [])?;
        Ok(())
    })
    .await?;
    let instances: i64 = db
        .main_read(|connection| {
            Ok(connection.query_row(
                "SELECT COUNT(*) FROM source_instances WHERE plugin_id='lx'",
                [],
                |row| row.get(0),
            )?)
        })
        .await?;
    assert_eq!(instances, 0);
    host.shutdown().await?;
    let db = Db::open(directory.path()).await?;
    let encrypted: String = db
        .main_read(|connection| {
            Ok(connection.query_row(
                "SELECT fields FROM source_instances WHERE plugin_id='chksz'",
                [],
                |row| row.get(0),
            )?)
        })
        .await?;
    assert!(!encrypted.contains("local-test-api-key"));
    let fallback_schedules: i64 = db.main_read(|connection|Ok(connection.query_row("SELECT COUNT(*) FROM source_schedules WHERE instance_id IN (SELECT id FROM source_instances WHERE plugin_id='chksz')",[],|row|row.get(0))?)).await?;
    assert_eq!(fallback_schedules, 0);
    Ok(())
}
