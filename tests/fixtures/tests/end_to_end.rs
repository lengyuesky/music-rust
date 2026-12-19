#![cfg(target_os = "linux")]

use std::{
    env, fs, io,
    net::TcpListener,
    os::unix::{fs::PermissionsExt as _, process::ExitStatusExt as _},
    path::Path,
    process::Stdio,
    time::Duration,
};

use anyhow::{Context as _, Result, bail, ensure};
use lxsc_host::{
    Host,
    config::Config,
    entrypoint,
    plugins::{
        client::CallError,
        supervisor::{PluginState, PluginTiming},
    },
};
use lxsc_proto::{
    ErrorCode, ErrorResponse, LINUX_AMD64, LINUX_ARM64, Manifest, Quality, header, path,
    platform::{SearchRequest, TrackRequest},
    source::{LoadInstanceRequest, MusicUrlRequest, SourceAction},
};
use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use reqwest::{Client, RequestBuilder, StatusCode, redirect::Policy};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    process::{Child, Command},
    time::{sleep, timeout},
};

const SOURCE_ID: &str = "fixture-source";
const PLATFORM_ID: &str = "fixture-platform";
const SERVICE_ID: &str = "fixture-service";
const COLLISION_ID: &str = "fixture-service-z";
const INITIAL_PASSWORD: &str = "fixture-only-password";
const HOST_PROCESS_MODE: &str = "LXSC_FIXTURE_HOST_PROCESS";
const WAIT: Duration = Duration::from_secs(15);
const TICK: Duration = Duration::from_millis(25);
const RESTART_DELAY: Duration = Duration::from_millis(100);

struct Fixture {
    json: &'static str,
    executable: &'static str,
}

const PLATFORM: Fixture = Fixture {
    json: include_str!("../platform/plugin.json"),
    executable: env!("CARGO_BIN_EXE_fixture-platform"),
};
const SERVICE: Fixture = Fixture {
    json: include_str!("../service/plugin.json"),
    executable: env!("CARGO_BIN_EXE_fixture-service"),
};

impl Fixture {
    fn stage(&self, data_dir: &Path, alternate_id: Option<&str>) -> Result<()> {
        let mut manifest: Manifest = serde_json::from_str(self.json)?;
        manifest.version = env!("CARGO_PKG_VERSION").into();
        if let Some(id) = alternate_id {
            manifest.id = id.into();
        }
        manifest.validate()?;
        let directory = data_dir
            .join("plugins")
            .join(manifest.kind.directory())
            .join(&manifest.id);
        let entry = directory.join(&manifest.entry[target()]);
        fs::create_dir_all(entry.parent().context("缺少入口的父目录")?)?;
        fs::copy(self.executable, &entry)?;
        fs::set_permissions(&entry, fs::Permissions::from_mode(0o755))?;
        fs::write(
            directory.join("plugin.json"),
            serde_json::to_vec(&manifest)?,
        )?;
        Ok(())
    }
}

fn target() -> &'static str {
    match env::consts::ARCH {
        "x86_64" => LINUX_AMD64,
        "aarch64" => LINUX_ARM64,
        other => panic!("没有架构 {other} 的示例插件入口"),
    }
}

fn data_dir() -> Result<TempDir> {
    // Unix 套接字的绝对路径必须足够短，不从调用方的工作目录或 TMPDIR 派生。
    Ok(tempfile::Builder::new()
        .prefix("lxsc-test-")
        .tempdir_in("/tmp")?)
}

async fn command_result(mut command: Command, purpose: &str) -> Result<()> {
    let result = command.output().await.with_context(|| purpose.to_owned())?;
    ensure!(
        result.status.success(),
        "{purpose}失败（{}）：\n{}{}",
        result.status,
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr),
    );
    Ok(())
}

async fn stage_packaged_source(data_dir: &Path) -> Result<()> {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"));
    let archive = data_dir.join("fixture-source.tar.gz");
    let source_dir = data_dir.join("fixture-source-package");
    fs::create_dir_all(&source_dir)?;
    let mut manifest: Manifest = serde_json::from_str(include_str!("../source/plugin.json"))?;
    manifest.version = env!("CARGO_PKG_VERSION").into();
    fs::write(
        source_dir.join("plugin.json"),
        serde_json::to_vec(&manifest)?,
    )?;
    let mut package = Command::new(fixtures.join("../../scripts/package-plugin"));
    package
        .arg(&source_dir)
        .arg(env!("CARGO_BIN_EXE_fixture-source"))
        .arg(&archive)
        .arg(target());
    command_result(package, "执行真实插件打包脚本").await?;

    let folder = data_dir.join("plugins/sources").join(SOURCE_ID);
    fs::create_dir_all(&folder)?;
    let mut unpack = Command::new("tar");
    unpack.arg("-xzf").arg(&archive).arg("-C").arg(&folder);
    command_result(unpack, "解包至宿主安装目录").await
}

async fn start_host(dir: &Path, timing: PluginTiming) -> Result<Host> {
    Host::start_with_timing(
        Config {
            listen: "127.0.0.1:0".into(),
            data_dir: dir.to_owned(),
            admin_password: INITIAL_PASSWORD.into(),
            ..Config::default()
        },
        timing,
    )
    .await
}

async fn until<T>(mut inspect: impl FnMut() -> Result<Option<T>>) -> Result<T> {
    timeout(WAIT, async {
        loop {
            if let Some(value) = inspect()? {
                return Ok(value);
            }
            sleep(TICK).await;
        }
    })
    .await
    .context("等待条件超时")?
}

async fn wait_ready(host: &Host, id: &str, previous: Option<u32>) -> Result<u32> {
    let supervisor = host.supervisor();
    until(|| {
        Ok(supervisor.status(id).and_then(|status| {
            status
                .pid
                .filter(|pid| status.state == PluginState::Ready && Some(*pid) != previous)
        }))
    })
    .await
    .with_context(|| format!("等待 {id} 就绪；状态：{:?}", supervisor.status(id)))
}

fn http_client() -> reqwest::ClientBuilder {
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(3))
}

async fn response_json(request: RequestBuilder) -> Result<Value> {
    let response = request.send().await?;
    let status = response.status();
    let text = response.text().await?;
    ensure!(status.is_success(), "收到意外响应 {status}：{text}");
    serde_json::from_str(&text).context("响应不是有效的 JSON")
}

#[tokio::test]
async fn 真实打包并加载三类插件() -> Result<()> {
    let dir = data_dir()?;
    stage_packaged_source(dir.path()).await?;
    PLATFORM.stage(dir.path(), None)?;
    SERVICE.stage(dir.path(), None)?;
    let host = start_host(dir.path(), PluginTiming::default()).await?;
    let pids = tokio::try_join!(
        wait_ready(&host, SOURCE_ID, None),
        wait_ready(&host, PLATFORM_ID, None),
        wait_ready(&host, SERVICE_ID, None),
    )?;
    assert_eq!(host.supervisor().list().len(), 3);

    let platform = host.supervisor().platform("fx")?;
    let page = platform
        .search_tracks(&SearchRequest {
            query: "测试查询".into(),
            page: 1,
            limit: 5,
        })
        .await?;
    assert_eq!(page.total, Some(1));
    assert!(!page.has_more);
    assert_eq!(page.items[0].name, "测试查询");
    assert_eq!(
        page.items[0].extra,
        Some(json!({"source": "fx", "songmid": "sample"}))
    );
    let track = platform
        .track(&TrackRequest {
            key: page.items[0].key.clone(),
        })
        .await?;
    assert_eq!(track.name, "示例曲目");
    assert_eq!(track.key, "sample");

    let source = host.supervisor().source(SOURCE_ID)?;
    for handle in [".", "..", "example.instance"] {
        assert!(matches!(
            source.unload(handle).await,
            Err(CallError::InvalidHandle)
        ));
    }
    let handle = "example-instance";
    let input = LoadInstanceRequest {
        payload_b64: None,
        fields: Default::default(),
    };
    let loaded = source.load(handle, &input).await?;
    assert_eq!(loaded.meta.name.as_deref(), Some("示例音源"));
    assert_eq!(loaded.capabilities[0].platform, "fx");
    assert_eq!(loaded.capabilities[0].actions, [SourceAction::MusicUrl]);
    assert_eq!(loaded.capabilities[0].qualities, [Quality::K320]);

    let playback = MusicUrlRequest {
        track,
        quality: Quality::K320,
    };
    let link = source.music_url(handle, &playback).await?;
    assert_eq!(link.url, "https://audio.invalid/sample.mp3");
    assert_eq!(link.quality, None);
    source.unload(handle).await?;
    source.unload(handle).await?;
    assert!(matches!(
        source.music_url(handle, &playback).await,
        Err(CallError::Remote { status: StatusCode::CONFLICT, error })
            if error.code == ErrorCode::InstanceNotLoaded,
    ));
    host.shutdown().await?;
    for pid in [pids.0, pids.1, pids.2] {
        wait_stopped(pid, false).await?;
    }
    Ok(())
}

#[tokio::test]
async fn 服务挂载转发请求并拒绝冲突和伪造令牌() -> Result<()> {
    let dir = data_dir()?;
    SERVICE.stage(dir.path(), None)?;
    SERVICE.stage(dir.path(), Some(COLLISION_ID))?;
    let host = start_host(dir.path(), PluginTiming::default()).await?;
    let service_pid = wait_ready(&host, SERVICE_ID, None).await?;
    let rejected = host.supervisor().enable(COLLISION_ID).await;
    assert!(rejected.is_err(), "相同挂载的后启用服务应被拒绝");
    let collision = host
        .supervisor()
        .status(COLLISION_ID)
        .context("缺少冲突服务的状态")?;
    assert_eq!(collision.state, PluginState::Disabled);
    assert!(!collision.enabled);
    assert_eq!(collision.pid, None);
    host.supervisor()
        .set_mount(COLLISION_ID, "second", true)
        .await?;
    assert!(
        host.supervisor().enable(COLLISION_ID).await.is_err(),
        "只有根路径冲突时也不得启用"
    );

    let client = http_client().build()?;
    let base = format!("http://{}", host.local_addr());
    let root = client.get(format!("{base}/")).send().await?;
    assert!(root.status().is_redirection());
    assert_eq!(root.headers()["location"], "/web/");
    assert_eq!(
        client.get(format!("{base}/healthz")).send().await?.status(),
        StatusCode::OK
    );

    let relative = "/rest/echo?a=%2B&empty=&a=2";
    let response = client
        .post(format!("{base}/demo{relative}"))
        .header("authorization", "Bearer client-owned")
        .header("x-fixture", "custom")
        .header("forwarded", "for=198.51.100.7;proto=https")
        .header("x-forwarded-for", "198.51.100.7")
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", "forged.invalid")
        .header("x-real-ip", "198.51.100.7")
        .header("x-lxsc-fixture", "forged")
        .header(header::CLIENT_IP, "198.51.100.7")
        .header(header::MOUNT, "/forged")
        .header(header::ORIGIN, "https://forged.invalid")
        .header(header::SECURE, "1")
        .header(header::REQUEST_ID, "forged")
        .header(header::TOKEN, "forged")
        .body("客户端请求体")
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(response.headers()["x-fixture"], "kept");
    assert!(
        !response
            .headers()
            .keys()
            .any(|name| name.as_str().starts_with("x-lxsc-"))
    );
    let echo: Value = response.json().await?;
    assert_eq!(echo["pid"], service_pid);
    assert_eq!(echo["uri"], relative);
    assert_eq!(echo["method"], "POST");
    assert_eq!(echo["mount"], "/demo");
    assert_eq!(echo["origin"], base);
    assert_eq!(echo["clientIp"], "127.0.0.1");
    assert_eq!(echo["secure"], false);
    assert_eq!(echo["authorization"], "Bearer client-owned");
    assert_eq!(echo["customHeader"], "custom");
    assert_eq!(echo["internalHeaderLeaked"], false);
    assert_eq!(echo["body"], "客户端请求体");
    assert_eq!(echo["greeting"], "来自默认配置");
    assert!(
        echo["requestId"]
            .as_str()
            .is_some_and(|id| !id.is_empty() && id != "forged")
    );

    let settings = [("greeting".into(), json!("运行中更新"))]
        .into_iter()
        .collect();
    host.supervisor().set_settings(SERVICE_ID, settings).await?;
    let root_echo = response_json(client.get(format!("{base}{relative}"))).await?;
    assert_eq!(root_echo["pid"], service_pid);
    assert_eq!(root_echo["uri"], relative);
    assert_eq!(root_echo["mount"], "");
    assert_eq!(root_echo["greeting"], "运行中更新");
    assert_ne!(root_echo["requestId"], echo["requestId"]);
    for (path, relative, mount) in [("/rest", "/rest", ""), ("/demo", "/", "/demo")] {
        let value = response_json(client.get(format!("{base}{path}"))).await?;
        assert_eq!(value["uri"], relative);
        assert_eq!(value["mount"], mount);
    }
    assert_eq!(
        client
            .get(format!("{base}/restful/echo"))
            .send()
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );

    // 控制面路径和字面的 /_c 前缀都要单层转义，不能成为另一路径的别名。
    for path in [
        "/v1/health?probe=%2F",
        "/_c/v1/health?probe=%2F",
        "/_c",
        "/_catalog",
    ] {
        let value = response_json(client.get(format!("{base}/demo{path}"))).await?;
        assert_eq!(value["uri"], path);
    }
    for kind in ["audio", "cover"] {
        let response = client
            .get(format!("{base}/rest/deliver/{kind}"))
            .send()
            .await?;
        // 音频与封面均已校验票据，此示例的伪票据必须拒绝。
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        assert!(
            !response
                .headers()
                .keys()
                .any(|name| name.as_str().starts_with("x-lxsc-"))
        );
    }

    for (socket_name, endpoint) in [
        ("host.sock", path::host::INFO),
        ("fixture-service.sock", path::HANDSHAKE),
    ] {
        let socket = dir.path().join("run").join(socket_name);
        assert_eq!(socket.metadata()?.permissions().mode() & 0o777, 0o600);
        let internal = http_client().unix_socket(socket).build()?;
        let url = format!("http://socket.invalid{endpoint}");
        assert_unauthorized(internal.get(&url)).await?;
        assert_unauthorized(internal.get(&url).bearer_auth("wrong-token")).await?;
        if socket_name == "fixture-service.sock" {
            let url = "http://socket.invalid/rest/echo";
            assert_unauthorized(internal.get(url)).await?;
            assert_unauthorized(internal.get(url).header(header::TOKEN, "wrong-token")).await?;
        }
    }

    host.shutdown().await
}

async fn assert_unauthorized(request: RequestBuilder) -> Result<()> {
    let response = request.send().await?;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        response.json::<ErrorResponse>().await?.error.code,
        ErrorCode::Unauthorized
    );
    Ok(())
}

#[tokio::test]
async fn 私有存储按插件隔离且跨重启保留() -> Result<()> {
    let dir = data_dir()?;
    SERVICE.stage(dir.path(), None)?;
    SERVICE.stage(dir.path(), Some(COLLISION_ID))?;
    let host = start_host(dir.path(), PluginTiming::default()).await?;
    let first_pid = wait_ready(&host, SERVICE_ID, None).await?;
    let supervisor = host.supervisor();
    supervisor.set_mount(COLLISION_ID, "second", false).await?;
    supervisor.enable(COLLISION_ID).await?;
    let second_pid = wait_ready(&host, COLLISION_ID, None).await?;
    assert_ne!(second_pid, first_pid);

    let client = http_client().build()?;
    let base = format!("http://{}", host.local_addr());
    let call = |mount, action| client.post(format!("{base}/{mount}/rest/storage/{action}"));
    let get = |mount| call(mount, "get").json(&json!({"keys": ["shared-key"]}));
    let put = |mount, value| {
        call(mount, "put").json(&json!({"items": [{"key": "shared-key", "value": value}]}))
    };

    assert_eq!(response_json(put("demo", "first")).await?, json!({}));
    assert_eq!(response_json(get("second")).await?, json!({"items": {}}));
    assert_eq!(response_json(put("second", "second")).await?, json!({}));
    assert_eq!(
        response_json(get("demo")).await?,
        json!({"items": {"shared-key": "first"}})
    );
    assert_eq!(
        response_json(get("second")).await?,
        json!({"items": {"shared-key": "second"}})
    );

    supervisor.restart(SERVICE_ID).await?;
    wait_ready(&host, SERVICE_ID, Some(first_pid)).await?;
    assert_eq!(
        response_json(get("demo")).await?,
        json!({"items": {"shared-key": "first"}})
    );
    assert_eq!(
        response_json(get("second")).await?,
        json!({"items": {"shared-key": "second"}})
    );
    host.shutdown().await
}

#[tokio::test]
async fn 杀死插件触发重启且第五次崩溃进入故障() -> Result<()> {
    let dir = data_dir()?;
    SERVICE.stage(dir.path(), None)?;
    let host = start_host(
        dir.path(),
        PluginTiming {
            restart_delays: [RESTART_DELAY; 4],
        },
    )
    .await?;
    let mut pid = wait_ready(&host, SERVICE_ID, None).await?;
    for crash in 1..=5 {
        send_signal(pid, Signal::SIGKILL)?;
        wait_stopped(pid, false).await?;
        if crash < 5 {
            pid = wait_ready(&host, SERVICE_ID, Some(pid)).await?;
        }
    }
    let supervisor = host.supervisor();
    until(|| {
        Ok(supervisor
            .status(SERVICE_ID)
            .filter(|status| status.state == PluginState::Fault))
    })
    .await
    .context("第五次崩溃未进入故障")?;
    sleep(RESTART_DELAY * 4).await;
    let status = supervisor
        .status(SERVICE_ID)
        .context("故障服务的状态丢失")?;
    assert_eq!(status.state, PluginState::Fault);
    assert_eq!(status.pid, None);
    assert!(status.last_error.is_some());

    // 整个宿主重启不会绕过需要管理员手动重启的故障锁定。
    host.shutdown().await?;
    let host = start_host(dir.path(), PluginTiming::default()).await?;
    let supervisor = host.supervisor();
    let status = supervisor
        .status(SERVICE_ID)
        .context("故障服务未从磁盘恢复")?;
    assert!(status.enabled);
    assert_eq!(status.state, PluginState::Fault);
    assert_eq!(status.pid, None);
    supervisor.restart(SERVICE_ID).await?;
    let recovered = wait_ready(&host, SERVICE_ID, Some(pid)).await?;
    host.shutdown().await?;
    wait_stopped(recovered, false).await
}

fn send_signal(pid: u32, signal: Signal) -> Result<()> {
    kill(Pid::from_raw(i32::try_from(pid)?), signal)?;
    Ok(())
}

fn proc_state(pid: u32) -> Result<Option<(String, u32)>> {
    let stat = match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(contents) => contents,
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                || error.raw_os_error() == Some(nix::errno::Errno::ESRCH as i32) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    };
    // comm 可以包含空格或右括号，所以从最后一个右括号后开始读 state / ppid。
    let (_, fields) = stat.rsplit_once(") ").context("/proc stat 格式不正确")?;
    let mut fields = fields.split_ascii_whitespace();
    let state = fields.next().context("/proc stat 缺少 state")?.to_owned();
    let parent = fields.next().context("/proc stat 缺少 ppid")?.parse()?;
    Ok(Some((state, parent)))
}

async fn wait_stopped(pid: u32, allow_orphan_zombie: bool) -> Result<()> {
    until(|| {
        Ok(match proc_state(pid)? {
            None => Some(()),
            Some((state, _)) if allow_orphan_zombie && state == "Z" => Some(()),
            _ => None,
        })
    })
    .await
    .with_context(|| format!("插件进程 {pid} 未退出或未被回收：{:?}", proc_state(pid)))
}

#[tokio::test]
async fn 宿主测试辅助进程() -> Result<()> {
    if env::var(HOST_PROCESS_MODE).as_deref().ok() == Some("1") {
        // 在独立进程里运行与 lxsc 二进制完全相同的启动、监听和信号处理代码。
        entrypoint().await?;
    }
    Ok(())
}

async fn wait_child_service(child: &mut Child, client: &Client, base: &str) -> Result<u32> {
    let host_pid = child.id().context("没有宿主子进程 PID")?;
    timeout(WAIT, async {
        loop {
            if let Some(status) = child.try_wait()? {
                bail!("宿主子进程未就绪便退出：{status}");
            }
            if let Ok(reply) = response_json(client.get(format!("{base}/rest/echo"))).await
                && let Some(pid) = reply["pid"].as_u64()
                && let Ok(pid) = u32::try_from(pid)
                && proc_state(pid)?.is_some_and(|(_, parent)| parent == host_pid)
            {
                return Ok(pid);
            }
            sleep(TICK).await;
        }
    })
    .await
    .context("等待独立宿主中的插件就绪超时")?
}

#[tokio::test]
async fn 宿主终止信号回收插件且意外死亡触发标准输入结束() -> Result<()> {
    let client = http_client().build()?;
    for signal in [Signal::SIGTERM, Signal::SIGINT, Signal::SIGKILL] {
        let dir = data_dir()?;
        SERVICE.stage(dir.path(), None)?;
        let reservation = TcpListener::bind("127.0.0.1:0")?;
        let addr = reservation.local_addr()?;
        let base = format!("http://{addr}");
        let log_file = dir.path().join("host.log");
        let log = fs::File::create_new(&log_file)?;
        let mut command = Command::new(env::current_exe()?);
        command
            .args(["--exact", "宿主测试辅助进程", "--nocapture"])
            .env_clear()
            .env(HOST_PROCESS_MODE, "1")
            .env("LXSC_DATA_DIR", dir.path())
            .env("LXSC_LISTEN", addr.to_string())
            .env("LXSC_ADMIN_PASSWORD", INITIAL_PASSWORD)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log))
            .kill_on_drop(true);
        drop(reservation);
        let mut child = command.spawn()?;
        let with_log = || {
            format!(
                "{signal} 场景的宿主日志：\n{}",
                fs::read_to_string(&log_file).unwrap_or_default()
            )
        };
        let plugin_pid = wait_child_service(&mut child, &client, &base)
            .await
            .with_context(with_log)?;
        send_signal(child.id().context("宿主进程已退出")?, signal)?;
        let status = timeout(WAIT, child.wait()).await.with_context(with_log)??;
        if signal == Signal::SIGKILL {
            assert_eq!(status.signal(), Some(Signal::SIGKILL as i32));
            // SIGKILL 时宿主不能 wait；容器的 PID 1 可能尚未回收已经退出的孤儿。
            wait_stopped(plugin_pid, true)
                .await
                .with_context(with_log)?;
        } else {
            assert!(
                status.success(),
                "{signal} 未正常退出：{status}，{}",
                with_log()
            );
            wait_stopped(plugin_pid, false)
                .await
                .with_context(with_log)?;
        }
    }
    Ok(())
}
