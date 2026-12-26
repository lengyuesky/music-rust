#![cfg(target_os = "linux")]

//! H2 真实宿主：空目录启动、真实打包、本地索引、热生命周期与失败回滚；不连公网。

use std::{collections::HashMap, fs, path::Path, sync::Arc, time::Duration};

use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Path as AxumPath, Request, State},
    http::StatusCode,
    response::Response,
    routing::get,
};
use lxsc_host::{
    Host,
    config::Config,
    db::Db,
    plugins::supervisor::PluginState,
    secret::{SecretBox, decrypt_fields},
};
use lxsc_proto::{
    LINUX_AMD64, LINUX_ARM64, Manifest,
    host::StorageGetRequest,
    platform::TrackRequest,
    source::{LoadInstanceRequest, MusicUrlRequest},
};
use reqwest::{Client, Method, RequestBuilder, header, redirect::Policy};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::{
    process::Command,
    task::JoinHandle,
    time::{sleep, timeout},
};

const SERVICE: &str = "fixture-h2-service";
const SOURCE: &str = "fixture-source";
const PLATFORM: &str = "fixture-platform";
const PASSWORD: &str = "h2-test-admin-password";
const PRIVATE_KEY: &str = "h2-private-plugin-key";

struct Repository {
    base: String,
    _directory: TempDir,
    task: JoinHandle<()>,
    files: Arc<HashMap<String, Bytes>>,
}
impl Drop for Repository {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn target() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        LINUX_ARM64
    } else {
        LINUX_AMD64
    }
}

async fn packaged(root: &Path, name: &str, mut manifest: Manifest, binary: &str) -> Result<Bytes> {
    let source = root.join(format!("source-{name}"));
    fs::create_dir(&source)?;
    manifest.entry.retain(|key, _| key == target());
    fs::write(source.join("plugin.json"), serde_json::to_vec(&manifest)?)?;
    let output = root.join(format!("{name}.tar.gz"));
    let command =
        Command::new(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/package-plugin"))
            .arg(source)
            .arg(binary)
            .arg(&output)
            .arg(target())
            .output()
            .await?;
    ensure!(
        command.status.success(),
        "真实插件打包失败：{}",
        String::from_utf8_lossy(&command.stderr)
    );
    Ok(Bytes::from(fs::read(output)?))
}
async fn serve_file(
    State(files): State<Arc<HashMap<String, Bytes>>>,
    AxumPath(name): AxumPath<String>,
) -> Result<Bytes, StatusCode> {
    files.get(&name).cloned().ok_or(StatusCode::NOT_FOUND)
}
async fn repository() -> Result<Repository> {
    let root = tempfile::tempdir_in("/tmp")?;
    let mut files = HashMap::new();
    let mut service: Manifest = serde_json::from_str(include_str!("../service/plugin.json"))?;
    service.id = SERVICE.into();
    service.settings.push(serde_json::from_value(json!({"key": "credential", "label": "密钥", "type": "secret", "required": false, "default": null}))?);
    for version in ["0.1.0", "0.2.0", "0.3.0", "0.4.0"] {
        service.version = version.into();
        let name = format!("service-{version}.tar.gz");
        // 0.4.0 包故意使用版本不同的 fixture-service 二进制，用真实握手失败验证回滚。
        let binary = if version == "0.4.0" {
            env!("CARGO_BIN_EXE_fixture-service")
        } else {
            env!("CARGO_BIN_EXE_fixture-h2-service")
        };
        files.insert(
            name.clone(),
            packaged(root.path(), &name, service.clone(), binary).await?,
        );
    }
    let mut source: Manifest = serde_json::from_str(include_str!("../source/plugin.json"))?;
    source.version = env!("CARGO_PKG_VERSION").into();
    let mut platform: Manifest = serde_json::from_str(include_str!("../platform/plugin.json"))?;
    platform.version = env!("CARGO_PKG_VERSION").into();
    files.insert(
        "source.tar.gz".into(),
        packaged(
            root.path(),
            "source",
            source,
            env!("CARGO_BIN_EXE_fixture-source"),
        )
        .await?,
    );
    files.insert(
        "platform.tar.gz".into(),
        packaged(
            root.path(),
            "platform",
            platform,
            env!("CARGO_BIN_EXE_fixture-platform"),
        )
        .await?,
    );
    let files = Arc::new(files);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let version = |name: &str, version: &str| {
        json!({"version": version, "protocol": 1, "url": format!("{base}/packages/{name}"),
        "sha256": hex::encode(Sha256::digest(&files[name])), "size": files[name].len()})
    };
    let versions: Vec<_> = ["0.1.0", "0.2.0", "0.3.0"]
        .into_iter()
        .map(|value| version(&format!("service-{value}.tar.gz"), value))
        .collect();
    let index = json!({"index": 1, "plugins": [
        {"id": SERVICE, "name": "服务示例", "kind": "service", "description": "本地真实包", "versions": versions},
        {"id": PLATFORM, "name": "平台示例", "kind": "platform", "description": "本地真实包", "versions": [version("platform.tar.gz", env!("CARGO_PKG_VERSION"))]},
        {"id": SOURCE, "name": "音源示例", "kind": "source", "description": "本地真实包", "versions": [version("source.tar.gz", env!("CARGO_PKG_VERSION"))]}
    ]});
    let mut bad_hash = index.clone();
    bad_hash["plugins"][0]["versions"][0]["sha256"] = json!("0".repeat(64));
    let mut bad_identity = index.clone();
    bad_identity["plugins"][0]["id"] = json!("other-service");
    let app = Router::new()
        .route(
            "/index.json",
            get(move || {
                let value = index.clone();
                async move { Json(value) }
            }),
        )
        .route(
            "/bad-hash.json",
            get(move || {
                let value = bad_hash.clone();
                async move { Json(value) }
            }),
        )
        .route(
            "/bad-identity.json",
            get(move || {
                let value = bad_identity.clone();
                async move { Json(value) }
            }),
        )
        .route("/packages/{name}", get(serve_file))
        .with_state(files.clone());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Ok(Repository {
        base,
        _directory: root,
        task,
        files,
    })
}
fn client() -> Result<Client> {
    Ok(Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(45))
        .build()?)
}
async fn login(client: &Client, base: &str, name: &str, password: &str) -> Result<String> {
    let response = client
        .post(format!("{base}/web/api/auth/login"))
        .header("origin", base)
        .json(&json!({"username": name, "password": password}))
        .send()
        .await?;
    ensure!(response.status() == StatusCode::OK, "网页登录失败");
    Ok(response.headers()[header::SET_COOKIE]
        .to_str()?
        .split(';')
        .next()
        .context("缺少会话 Cookie")?
        .into())
}
fn api(client: &Client, base: &str, cookie: &str, method: Method, path: &str) -> RequestBuilder {
    client
        .request(method, format!("{base}/web/api{path}"))
        .header(header::COOKIE, cookie)
        .header("origin", base)
        .header("sec-fetch-site", "same-origin")
        .header(header::CONTENT_TYPE, "application/json")
}
async fn response(request: RequestBuilder, expected: StatusCode) -> Result<Value> {
    let response = request.send().await?;
    let status = response.status();
    let bytes = response.bytes().await?;
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).context("响应不是 JSON")?
    };
    ensure!(
        status == expected,
        "收到 HTTP {status}，期望 {expected}：{value}"
    );
    Ok(value)
}
async fn ready(host: &Host, id: &str, previous: Option<u32>) -> Result<u32> {
    timeout(Duration::from_secs(20), async {
        loop {
            if let Some(status) = host.supervisor().status(id)
                && status.state == PluginState::Ready
                && let Some(pid) = status.pid
                && Some(pid) != previous
            {
                return Ok(pid);
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .context("等待插件热启动超时")?
}
async fn confirm(client: &Client, base: &str, cookie: &str, preview: &Value) -> Result<Value> {
    response(
        api(
            client,
            base,
            cookie,
            Method::POST,
            "/plugins/install/confirm",
        )
        .json(&json!({"confirmToken": preview["confirmToken"]})),
        StatusCode::OK,
    )
    .await
}
fn assert_clean(directory: &Path) -> Result<()> {
    ensure!(
        fs::read_dir(directory.join("plugins/.staging"))?.count() == 0,
        "暂存目录有残留"
    );
    ensure!(
        fs::read_dir(directory.join("plugins/.backup"))?.count() == 0,
        "成功操作的备份目录有残留"
    );
    Ok(())
}
async fn host(directory: &Path, repository: &Repository) -> Result<Host> {
    Host::start(Config {
        listen: "127.0.0.1:0".into(),
        data_dir: directory.into(),
        admin_password: PASSWORD.into(),
        plugin_index: format!("{}/index.json", repository.base),
        ..Config::default()
    })
    .await
}
async fn allow_private(client: &Client, base: &str, cookie: &str) -> Result<()> {
    response(
        api(client, base, cookie, Method::PUT, "/settings")
            .json(&json!({"networkAllowPrivate": true})),
        StatusCode::OK,
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn 空宿主经索引url上传热安装升级挂载设置启停重启卸载() -> Result<()> {
    let repository = repository().await?;
    let directory = tempfile::Builder::new()
        .prefix("h2-e2e-")
        .tempdir_in("/tmp")?;
    let host = host(directory.path(), &repository).await?;
    let http = client()?;
    let base = format!("http://{}", host.local_addr());
    let cookie = login(&http, &base, "admin", PASSWORD).await?;
    let result = async {
        let services = response(api(&http, &base, &cookie, Method::GET, "/plugins/services"), StatusCode::OK).await?;
        assert_eq!(services["installedCount"], 0); assert_eq!(services["items"], json!([]));
        let restricted = response(api(&http, &base, &cookie, Method::GET, "/plugins/index"), StatusCode::BAD_REQUEST).await?;
        assert_eq!(restricted["error"]["code"], "bad_request", "默认不放行本地下载");
        allow_private(&http, &base, &cookie).await?;
        let index = response(api(&http, &base, &cookie, Method::GET, "/plugins/index"), StatusCode::OK).await?;
        assert_eq!(index["plugins"].as_array().unwrap().len(), 3);
        assert_eq!(index["plugins"][0]["versions"][0]["compatible"], true);
        for (index_name, id) in [("bad-hash.json", SERVICE), ("bad-identity.json", "other-service")] {
            let error = response(api(&http, &base, &cookie, Method::POST, "/plugins/install/index")
                .json(&json!({"indexUrl": format!("{}/{index_name}", repository.base), "id": id, "version": "0.1.0"})), StatusCode::BAD_REQUEST).await?;
            assert_eq!(error["error"]["code"], "bad_request");
            assert!(host.supervisor().list().is_empty()); assert_clean(directory.path())?;
        }
        let installed = response(api(&http, &base, &cookie, Method::POST, "/plugins/install/index")
            .json(&json!({"id": SERVICE, "version": "0.1.0"})), StatusCode::CREATED).await?;
        assert_eq!(installed["plugin"]["state"], "ready");
        let old_pid = ready(&host, SERVICE, None).await?;
        let echo = response(http.get(format!("{base}/demo/rest/echo")), StatusCode::OK).await?;
        assert_eq!(echo["pid"], old_pid); assert_eq!(echo["greeting"], "来自默认配置");
        response(api(&http, &base, &cookie, Method::PUT, &format!("/plugins/{SERVICE}/mount"))
            .json(&json!({"segment": "music", "rootMount": false})), StatusCode::OK).await?;
        for path in ["/demo/rest/echo", "/rest/echo"] { assert_eq!(http.get(format!("{base}{path}")).send().await?.status(), StatusCode::NOT_FOUND); }
        response(api(&http, &base, &cookie, Method::PUT, &format!("/plugins/{SERVICE}/mount"))
            .json(&json!({"segment": "web", "rootMount": true})), StatusCode::CONFLICT).await?;
        let saved = response(api(&http, &base, &cookie, Method::PUT, &format!("/plugins/{SERVICE}/settings"))
            .json(&json!({"settings": {"greeting": "热配置", "credential": PRIVATE_KEY}})), StatusCode::OK).await?;
        assert_eq!(saved["plugin"]["settings"]["credential"], json!({"isSet": true}));
        assert!(saved["plugin"]["settingsSchema"][1]["default"].is_null());
        assert!(!saved.to_string().contains(PRIVATE_KEY));
        let echo = response(http.get(format!("{base}/music/rest/echo")), StatusCode::OK).await?;
        assert_eq!(echo["greeting"], "热配置"); assert_eq!(echo["credentialConfigured"], true); assert_eq!(echo["pid"], old_pid);
        let db = Db::open(directory.path()).await?;
        let before = db.plugin(SERVICE).await?.unwrap();
        let secret = SecretBox::load(directory.path(), None)?;
        let manifest = host.supervisor().manifest(SERVICE).unwrap();
        assert!(!serde_json::to_string(&before.settings)?.contains(PRIVATE_KEY));
        assert_eq!(decrypt_fields(&manifest.settings, &before.settings, &secret)?["credential"], PRIVATE_KEY);
        let list = response(api(&http, &base, &cookie, Method::GET, "/plugins"), StatusCode::OK).await?;
        assert_eq!(list["items"][0]["settings"]["credential"]["isSet"], true);
        let index = response(api(&http, &base, &cookie, Method::GET, "/plugins/index"), StatusCode::OK).await?;
        assert_eq!(index["plugins"][0]["installed"], true); assert_eq!(index["plugins"][0]["updateAvailable"], true);
        response(api(&http, &base, &cookie, Method::POST, "/plugins/install/index")
            .json(&json!({"id": SERVICE, "version": "0.2.0"})), StatusCode::CONFLICT).await?;
        response(api(&http, &base, &cookie, Method::POST, "/plugins/install/index")
            .json(&json!({"id": SERVICE, "version": "0.2.0", "upgrade": true})), StatusCode::OK).await?;
        let upgraded_pid = ready(&host, SERVICE, Some(old_pid)).await?;
        let upgraded = db.plugin(SERVICE).await?.unwrap();
        assert_eq!(upgraded.version, "0.2.0"); assert_eq!(upgraded.settings, before.settings);
        assert_eq!(upgraded.segment, before.segment); assert_eq!(upgraded.root_mount, before.root_mount);
        assert_eq!(upgraded.installed_at, before.installed_at);
        let preview = response(api(&http, &base, &cookie, Method::POST, "/plugins/install/url/preview")
            .json(&json!({"url": format!("{}/packages/service-0.3.0.tar.gz", repository.base), "upgrade": true})), StatusCode::OK).await?;
        assert_eq!(preview["plugin"]["id"], SERVICE); assert_eq!(preview["plugin"]["previousVersion"], "0.2.0");
        assert_eq!(host.supervisor().manifest(SERVICE).unwrap().version, "0.2.0");
        assert_eq!(ready(&host, SERVICE, None).await?, upgraded_pid, "预检不能停掉旧插件");
        let confirmed = confirm(&http, &base, &cookie, &preview).await?;
        assert_eq!(confirmed["plugin"]["version"], "0.3.0"); assert_eq!(confirmed["plugin"]["state"], "ready");
        response(api(&http, &base, &cookie, Method::POST, "/plugins/install/confirm")
            .json(&json!({"confirmToken": preview["confirmToken"]})), StatusCode::NOT_FOUND).await?;
        let preview = response(api(&http, &base, &cookie, Method::POST, "/plugins/install/url/preview")
            .json(&json!({"url": format!("{}/packages/platform.tar.gz", repository.base)})), StatusCode::OK).await?;
        confirm(&http, &base, &cookie, &preview).await?;
        let track = host.supervisor().platform("fx")?.track(&TrackRequest {key: "sample".into()}).await?;
        let preview = response(http.post(format!("{base}/web/api/plugins/install/upload/preview"))
            .header(header::COOKIE, &cookie).header("origin", &base).header("sec-fetch-site", "same-origin")
            .header(header::CONTENT_TYPE, "application/gzip").body(repository.files["source.tar.gz"].clone()), StatusCode::OK).await?;
        assert_eq!(preview["plugin"]["origin"], "upload");
        confirm(&http, &base, &cookie, &preview).await?;
        let source = host.supervisor().source(SOURCE)?;
        source.load("h2-instance", &LoadInstanceRequest {payload_b64: None, fields: Default::default()}).await?;
        let link = source.music_url("h2-instance", &MusicUrlRequest {track, quality: lxsc_proto::Quality::K320}).await?;
        assert_eq!(link.url, "https://audio.invalid/sample.mp3");
        response(api(&http, &base, &cookie, Method::POST, "/users").json(&json!({"name": "listener", "password": "listener-password", "isAdmin": false})), StatusCode::CREATED).await?;
        let listener_cookie = login(&http, &base, "listener", "listener-password").await?;
        let services = response(api(&http, &base, &listener_cookie, Method::GET, "/plugins/services"), StatusCode::OK).await?;
        assert_eq!(services["installedCount"], 3); assert_eq!(services["items"][0]["segment"], "music");
        response(api(&http, &base, &listener_cookie, Method::GET, "/plugins"), StatusCode::FORBIDDEN).await?;
        response(api(&http, &base, &cookie, Method::POST, &format!("/plugins/{SERVICE}/disable")).json(&json!({})), StatusCode::OK).await?;
        assert_eq!(http.get(format!("{base}/music/rest/echo")).send().await?.status(), StatusCode::NOT_FOUND);
        response(api(&http, &base, &cookie, Method::POST, &format!("/plugins/{SERVICE}/restart")).json(&json!({})), StatusCode::BAD_REQUEST).await?;
        response(api(&http, &base, &cookie, Method::POST, &format!("/plugins/{SERVICE}/enable")).json(&json!({})), StatusCode::OK).await?;
        let pid = ready(&host, SERVICE, None).await?;
        response(api(&http, &base, &cookie, Method::POST, &format!("/plugins/{SERVICE}/restart")).json(&json!({})), StatusCode::OK).await?;
        ready(&host, SERVICE, Some(pid)).await?;
        response(http.post(format!("{base}/music/rest/storage/put")).json(&json!({"items": [{"key": "saved", "value": {"persistent": true}}]})), StatusCode::OK).await?;
        response(api(&http, &base, &cookie, Method::DELETE, &format!("/plugins/{SERVICE}?clearStorage=false")), StatusCode::NO_CONTENT).await?;
        assert_eq!(http.get(format!("{base}/music/rest/echo")).send().await?.status(), StatusCode::NOT_FOUND);
        assert!(host.supervisor().status(SERVICE).is_none());
        assert_eq!(db.storage_get(SERVICE, StorageGetRequest {keys: vec!["saved".into()]}).await?.items["saved"], json!({"persistent": true}));
        response(api(&http, &base, &cookie, Method::POST, "/plugins/install/index").json(&json!({"id": SERVICE, "version": "0.1.0"})), StatusCode::CREATED).await?;
        response(api(&http, &base, &cookie, Method::DELETE, &format!("/plugins/{SERVICE}?clearStorage=true")), StatusCode::NO_CONTENT).await?;
        assert!(db.storage_get(SERVICE, StorageGetRequest {keys: vec!["saved".into()]}).await?.items.is_empty());
        for id in [SOURCE, PLATFORM] { response(api(&http, &base, &cookie, Method::DELETE, &format!("/plugins/{id}?clearStorage=true")), StatusCode::NO_CONTENT).await?; }
        assert!(host.supervisor().source(SOURCE).is_err()); assert!(host.supervisor().platform("fx").is_err());
        let services = response(api(&http, &base, &cookie, Method::GET, "/plugins/services"), StatusCode::OK).await?;
        assert_eq!(services["installedCount"], 0); assert_clean(directory.path())?;
        assert_eq!(base, format!("http://{}", host.local_addr()), "全程使用同一宿主监听地址");
        Ok::<_, anyhow::Error>(())
    }.await;
    host.shutdown().await?;
    result
}

struct LocalAudio {
    url: String,
    bytes: Bytes,
    task: JoinHandle<()>,
}
impl Drop for LocalAudio {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn local_audio() -> Result<LocalAudio> {
    let output = timeout(
        Duration::from_secs(30),
        Command::new("ffmpeg")
            .kill_on_drop(true)
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=44100",
                "-t",
                "2",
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
    .context("回归音频生成超时")??;
    ensure!(output.status.success(), "回归音频生成失败");
    let bytes = Bytes::from(output.stdout);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/audio", listener.local_addr()?);
    let content = bytes.clone();
    let app = Router::new().route(
        "/audio",
        get(move |request: Request| {
            let content = content.clone();
            async move {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "audio/mpeg")
                    .header(header::CONTENT_LENGTH, content.len().to_string())
                    .header(header::ETAG, "\"rollback-audio\"")
                    .body(if request.method() == Method::HEAD {
                        Body::empty()
                    } else {
                        Body::from(content)
                    })
                    .unwrap()
            }
        }),
    );
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Ok(LocalAudio { url, bytes, task })
}

async fn upload_preview(
    http: &Client,
    base: &str,
    cookie: &str,
    package: Bytes,
    upgrade: bool,
) -> Result<Value> {
    response(
        http.post(format!(
            "{base}/web/api/plugins/install/upload/preview?upgrade={upgrade}"
        ))
        .header(header::COOKIE, cookie)
        .header("origin", base)
        .header("sec-fetch-site", "same-origin")
        .header(header::CONTENT_TYPE, "application/gzip")
        .body(package),
        StatusCode::OK,
    )
    .await
}

async fn configured_sources(
    http: &Client,
    base: &str,
    cookie: &str,
    ids: &[String],
) -> Result<Value> {
    timeout(Duration::from_secs(5), async {
        loop {
            let list = response(
                api(http, base, cookie, Method::GET, "/sources"),
                StatusCode::OK,
            )
            .await?;
            if let Some(instances) = list["items"][0]["instances"].as_array()
                && instances.len() == ids.len()
                && instances.iter().all(|instance| {
                    instance["state"] == "ready" && ids.iter().any(|id| instance["id"] == *id)
                })
            {
                return Ok(list);
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .context("回滚后原有音源实例未恢复就绪")?
}

async fn source_rollback(single: bool) -> Result<()> {
    let audio = local_audio().await?;
    let directory = tempfile::tempdir_in("/tmp")?;
    let packages = tempfile::tempdir_in("/tmp")?;
    let mut manifest: Manifest = serde_json::from_str(include_str!("../source/plugin.json"))?;
    manifest.version = env!("CARGO_PKG_VERSION").into();
    let source = manifest.source.as_mut().context("夹具缺少音源清单")?;
    source.instances = if single {
        lxsc_proto::InstanceMode::Single
    } else {
        lxsc_proto::InstanceMode::Multiple
    };
    source.instance.fields = vec![serde_json::from_value(
        json!({"key":"url","label":"本地音频","type":"string","required":true}),
    )?];
    let old_package = packaged(
        packages.path(),
        "old",
        manifest.clone(),
        env!("CARGO_BIN_EXE_fixture-source"),
    )
    .await?;
    manifest.version = "0.2.0".into();
    let bad_package = packaged(
        packages.path(),
        "bad",
        manifest,
        env!("CARGO_BIN_EXE_fixture-source"),
    )
    .await?;
    let host = Host::start(Config {
        data_dir: directory.path().into(),
        listen: "127.0.0.1:0".into(),
        admin_password: PASSWORD.into(),
        ..Config::default()
    })
    .await?;
    let result = async {
        let http = client()?;
        let base = format!("http://{}", host.local_addr());
        let cookie = login(&http, &base, "admin", PASSWORD).await?;
        allow_private(&http, &base, &cookie).await?;
        let preview = upload_preview(&http, &base, &cookie, old_package, false).await?;
        confirm(&http, &base, &cookie, &preview).await?;
        let mut ids = Vec::new();
        if single {
            let draft = timeout(Duration::from_secs(5), async {
                loop {
                    let list = response(api(&http, &base, &cookie, Method::GET, "/sources"), StatusCode::OK).await?;
                    if let Some(id) = list["items"][0]["instances"][0]["id"].as_str() { return Ok::<_, anyhow::Error>(id.to_owned()); }
                    sleep(Duration::from_millis(10)).await;
                }
            }).await.context("唯一音源没有创建草稿")??;
            response(api(&http, &base, &cookie, Method::PATCH, &format!("/sources/instances/{draft}"))
                .json(&json!({"name":"回滚前唯一实例","fields":{"url":audio.url}})), StatusCode::OK).await?;
            ids.push(draft);
        } else {
            for name in ["回滚前实例甲", "回滚前实例乙"] {
                let value = response(api(&http, &base, &cookie, Method::POST, "/sources/instances")
                    .json(&json!({"pluginId":SOURCE,"name":name,"fields":{"url":audio.url}})), StatusCode::OK).await?;
                ids.push(value["id"].as_str().context("音源实例缺少 ID")?.into());
            }
        }
        let before = configured_sources(&http, &base, &cookie, &ids).await?;
        let db = Db::open(directory.path()).await?;
        db.upsert_tracks(vec![serde_json::from_value(json!({"id":"tr-fx-sample","platform":"fx","key":"sample","name":"回滚播放曲目","artists":[{"name":"离线测试歌手"}],"album":null,"durationMs":2_000,"cover":null,"qualities":["320k"],"extra":null}))?]).await?;
        let previous_generation = host.supervisor().generation(SOURCE);
        let mut events = host.supervisor().subscribe_events();
        let preview = upload_preview(&http, &base, &cookie, bad_package, true).await?;
        let failed = response(api(&http, &base, &cookie, Method::POST, "/plugins/install/confirm")
            .json(&json!({"confirmToken":preview["confirmToken"]})), StatusCode::SERVICE_UNAVAILABLE).await?;
        ensure!(failed["error"]["message"].as_str().is_some_and(|text| text.contains("回滚")), "握手失败没有执行热回滚");
        let restored = configured_sources(&http, &base, &cookie, &ids).await?;
        ensure!(host.supervisor().generation(SOURCE) != previous_generation, "回滚后未重启旧音源进程");
        ensure!(host.supervisor().manifest(SOURCE).context("回滚丢失监管清单")?.version == env!("CARGO_PKG_VERSION"), "未恢复旧清单");
        while let Ok(event) = events.try_recv() { ensure!(event.state != PluginState::Removed, "失败回滚误发 Removed"); }
        for id in &ids {
            let old = before["items"][0]["instances"].as_array().unwrap().iter().find(|item| item["id"] == *id).unwrap();
            let new = restored["items"][0]["instances"].as_array().unwrap().iter().find(|item| item["id"] == *id).unwrap();
            for field in ["name", "fields", "fingerprint", "capabilities", "payloadBytes"] { ensure!(old[field] == new[field], "回滚改变原实例 {field}"); }
            let test = response(api(&http, &base, &cookie, Method::POST, &format!("/sources/instances/{id}/test"))
                .json(&json!({"trackId":"tr-fx-sample","quality":"320k"})), StatusCode::OK).await?;
            ensure!(test["media"]["length"] == audio.bytes.len(), "原实例不在播放候选中或句柄未重新装载：{test}");
        }
        db.main_write(|connection| {
            connection.execute_batch("CREATE TRIGGER reject_source_uninstall BEFORE DELETE ON plugins WHEN OLD.id='fixture-source' BEGIN SELECT RAISE(ABORT, '模拟音源卸载失败'); END;")?;
            Ok(())
        }).await?;
        response(api(&http, &base, &cookie, Method::DELETE, &format!("/plugins/{SOURCE}")), StatusCode::SERVICE_UNAVAILABLE).await?;
        configured_sources(&http, &base, &cookie, &ids).await?;
        while let Ok(event) = events.try_recv() { ensure!(event.state != PluginState::Removed, "卸载回滚误发 Removed"); }
        for id in &ids {
            response(api(&http, &base, &cookie, Method::POST, &format!("/sources/instances/{id}/test"))
                .json(&json!({"trackId":"tr-fx-sample","quality":"320k"})), StatusCode::OK).await?;
        }
        let count: i64 = db.main_read(|connection| Ok(connection.query_row("SELECT count(*) FROM source_instances WHERE plugin_id='fixture-source'", [], |row| row.get(0))?)).await?;
        ensure!(count as usize == ids.len(), "回滚后数据库实例数量变化");
        assert_clean(directory.path())?;
        Ok(())
    }.await;
    host.shutdown().await?;
    result
}

#[tokio::test]
async fn single已配音源握手升级及卸载失败回滚后实例接口和播放候选完整保留() -> Result<()> {
    source_rollback(true).await
}

#[tokio::test]
async fn multiple已配音源握手升级及卸载失败回滚后全部实例重新装载() -> Result<()> {
    source_rollback(false).await
}

#[tokio::test]
async fn 启用插件升级握手失败热回滚并验证取消陈旧确认和故障解除() -> Result<()> {
    let repository = repository().await?;
    let directory = tempfile::Builder::new()
        .prefix("h2-rollback-")
        .tempdir_in("/tmp")?;
    let host = host(directory.path(), &repository).await?;
    let http = client()?;
    let base = format!("http://{}", host.local_addr());
    let cookie = login(&http, &base, "admin", PASSWORD).await?;
    let result = async {
        allow_private(&http, &base, &cookie).await?;
        response(api(&http, &base, &cookie, Method::POST, "/plugins/install/index").json(&json!({"id": SERVICE, "version": "0.1.0"})), StatusCode::CREATED).await?;
        response(api(&http, &base, &cookie, Method::PUT, &format!("/plugins/{SERVICE}/settings")).json(&json!({"settings": {"greeting": "回滚保留", "credential": PRIVATE_KEY}})), StatusCode::OK).await?;
        let before_pid = ready(&host, SERVICE, None).await?;
        let db = Db::open(directory.path()).await?;
        let before = db.plugin(SERVICE).await?.unwrap();
        let preview = response(api(&http, &base, &cookie, Method::POST, "/plugins/install/url/preview")
            .json(&json!({"url": format!("{}/packages/service-0.4.0.tar.gz", repository.base), "upgrade": true})), StatusCode::OK).await?;
        let failed = response(api(&http, &base, &cookie, Method::POST, "/plugins/install/confirm")
            .json(&json!({"confirmToken": preview["confirmToken"]})), StatusCode::SERVICE_UNAVAILABLE).await?;
        assert!(failed["error"]["message"].as_str().unwrap().contains("回滚"));
        assert_eq!(host.supervisor().manifest(SERVICE).unwrap().version, "0.1.0");
        let restored = db.plugin(SERVICE).await?.unwrap();
        assert_eq!(restored.version, before.version); assert_eq!(restored.settings, before.settings);
        assert_eq!(restored.installed_at, before.installed_at); assert_eq!(restored.origin_url, before.origin_url);
        let echo = response(http.get(format!("{base}/demo/rest/echo")), StatusCode::OK).await?;
        assert_eq!(echo["greeting"], "回滚保留"); assert_eq!(echo["credentialConfigured"], true);
        let restored_pid = ready(&host, SERVICE, Some(before_pid)).await?;
        let preview = response(api(&http, &base, &cookie, Method::POST, "/plugins/install/url/preview")
            .json(&json!({"url": format!("{}/packages/service-0.2.0.tar.gz", repository.base), "upgrade": true})), StatusCode::OK).await?;
        response(api(&http, &base, &cookie, Method::DELETE, &format!("/plugins/install/staging/{}", preview["confirmToken"].as_str().unwrap())), StatusCode::NO_CONTENT).await?;
        response(api(&http, &base, &cookie, Method::POST, "/plugins/install/confirm").json(&json!({"confirmToken": preview["confirmToken"]})), StatusCode::NOT_FOUND).await?;
        let preview = response(api(&http, &base, &cookie, Method::POST, "/plugins/install/url/preview")
            .json(&json!({"url": format!("{}/packages/service-0.2.0.tar.gz", repository.base), "upgrade": true})), StatusCode::OK).await?;
        response(api(&http, &base, &cookie, Method::PUT, &format!("/plugins/{SERVICE}/settings")).json(&json!({"settings": {"greeting": "预检后修改"}})), StatusCode::OK).await?;
        response(api(&http, &base, &cookie, Method::POST, "/plugins/install/confirm").json(&json!({"confirmToken": preview["confirmToken"]})), StatusCode::CONFLICT).await?;
        assert_eq!(ready(&host, SERVICE, None).await?, restored_pid);
        let fault_key = format!("plugin-fault:{SERVICE}");
        let insert_key = fault_key.clone();
        db.main_write(move |connection| { connection.execute("INSERT INTO meta(key, value) VALUES (?1, '模拟跨重启持久故障')", [insert_key])?; Ok(()) }).await?;
        let detail = response(api(&http, &base, &cookie, Method::GET, &format!("/plugins/{SERVICE}")), StatusCode::OK).await?;
        assert_eq!(detail["plugin"]["fault"], true);
        response(api(&http, &base, &cookie, Method::POST, &format!("/plugins/{SERVICE}/restart")).json(&json!({})), StatusCode::OK).await?;
        ready(&host, SERVICE, Some(restored_pid)).await?;
        let count = db.main_read(move |connection| Ok(connection.query_row("SELECT COUNT(*) FROM meta WHERE key = ?1", [fault_key], |row| row.get::<_, i64>(0))?)).await?;
        assert_eq!(count, 0); assert_clean(directory.path())?;
        Ok::<_, anyhow::Error>(())
    }.await;
    host.shutdown().await?;
    result
}
