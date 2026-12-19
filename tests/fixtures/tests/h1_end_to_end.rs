#![cfg(target_os = "linux")]

//! H1 真实宿主回归：临时数据目录、本地 TCP 和 Unix 套接字，不依赖公网。

use std::{fs, os::unix::fs::PermissionsExt, path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use lxsc_host::{
    Host, config::Config, db::Db, plugins::supervisor::PluginState, secret::redact_fields,
};
use lxsc_proto::{LINUX_AMD64, LINUX_ARM64, Manifest};
use reqwest::{Client, Method, RequestBuilder, StatusCode, header, redirect::Policy};
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};

const PASSWORD: &str = "fixture-only-password";

fn client() -> Result<Client> {
    Ok(Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(5))
        .build()?)
}

fn config(directory: &Path) -> Config {
    Config {
        listen: "127.0.0.1:0".into(),
        data_dir: directory.into(),
        admin_password: PASSWORD.into(),
        ..Config::default()
    }
}

fn stage(directory: &Path, raw: &str, binary: &str, secret: bool) -> Result<Manifest> {
    let mut manifest: Manifest = serde_json::from_str(raw)?;
    manifest.version = env!("CARGO_PKG_VERSION").into();
    if secret {
        manifest.settings[0].field_type = lxsc_proto::FieldType::Secret;
    }
    let package = directory
        .join("plugins")
        .join(manifest.kind.directory())
        .join(&manifest.id);
    let target = if cfg!(target_arch = "aarch64") {
        LINUX_ARM64
    } else {
        LINUX_AMD64
    };
    let entry = package.join(&manifest.entry[target]);
    fs::create_dir_all(entry.parent().context("插件入口没有父目录")?)?;
    fs::copy(binary, &entry)?;
    fs::set_permissions(&entry, fs::Permissions::from_mode(0o755))?;
    fs::write(package.join("plugin.json"), serde_json::to_vec(&manifest)?)?;
    Ok(manifest)
}

fn stage_service(directory: &Path, secret: bool) -> Result<Manifest> {
    stage(
        directory,
        include_str!("../service/plugin.json"),
        env!("CARGO_BIN_EXE_fixture-service"),
        secret,
    )
}

async fn ready(host: &Host, id: &str, previous: Option<u32>) -> Result<u32> {
    timeout(Duration::from_secs(15), async {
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
    .context("等待示例插件就绪超时")?
}

fn plugin_token(pid: u32) -> Result<String> {
    let environment = fs::read(format!("/proc/{pid}/environ"))?;
    let value = environment
        .split(|byte| *byte == 0)
        .find_map(|entry| entry.strip_prefix(b"LXSC_PLUGIN_TOKEN="))
        .context("示例插件环境中没有令牌")?;
    Ok(String::from_utf8(value.to_vec())?)
}

fn host_client(directory: &Path) -> Result<Client> {
    Ok(Client::builder()
        .unix_socket(directory.join("run/host.sock"))
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()?)
}

fn capability(client: &Client, token: &str, method: Method, path: &str) -> RequestBuilder {
    client
        .request(method, format!("http://host.invalid/v1/host{path}"))
        .bearer_auth(token)
}

async fn json_response(request: RequestBuilder, expected: StatusCode) -> Result<Value> {
    let response = request.send().await?;
    let status = response.status();
    let value: Value = response.json().await?;
    ensure!(
        status == expected,
        "收到意外 HTTP {status}，期望 {expected}：{value}"
    );
    Ok(value)
}

async fn login(client: &Client, base: &str, username: &str, password: &str) -> Result<String> {
    let response = client
        .post(format!("{base}/web/api/auth/login"))
        .header("origin", base)
        .json(&json!({"username": username, "password": password}))
        .send()
        .await?;
    ensure!(response.status() == StatusCode::OK, "网页登录失败");
    let cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .context("没有设置会话 Cookie")?
        .to_str()?
        .split(';')
        .next()
        .context("Cookie 为空")?
        .to_owned();
    Ok(cookie)
}

#[tokio::test]
async fn 空用户库必须配置首启口令且已有用户重启不需要口令() -> Result<()> {
    let directory = tempfile::Builder::new()
        .prefix("h1-empty-")
        .tempdir_in("/tmp")?;
    let mut startup = config(directory.path());
    startup.admin_password.clear();
    let error = match Host::start(startup.clone()).await {
        Ok(host) => {
            host.shutdown().await?;
            anyhow::bail!("无口令且空用户库不应启动");
        }
        Err(error) => error,
    };
    let message = error.to_string();
    assert!(message.contains("LXSC_ADMIN_PASSWORD"));
    assert!(message.contains("config.yaml"));
    let host = Host::start(config(directory.path())).await?;
    host.shutdown().await?;
    let db = Db::open(directory.path()).await?;
    let count = db
        .main_read(|connection| {
            Ok(connection.query_row(
                "SELECT count(*) FROM users WHERE is_admin = 1",
                [],
                |row| row.get::<_, i64>(0),
            )?)
        })
        .await?;
    assert_eq!(count, 1);
    let host = Host::start(startup).await?;
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn 真实_http完成登录受保护接口保存设置登出及重启失效() -> Result<()> {
    let directory = tempfile::Builder::new()
        .prefix("h1-http-")
        .tempdir_in("/tmp")?;
    let host = Host::start(config(directory.path())).await?;
    let http = client()?;
    let base = format!("http://{}", host.local_addr());
    let cookie = login(&http, &base, "admin", PASSWORD).await?;
    let result = async {
        let users = json_response(
            http.get(format!("{base}/web/api/users"))
                .header(header::COOKIE, &cookie),
            StatusCode::OK,
        )
        .await?;
        assert_eq!(users["total"], 1);
        assert!(!users.to_string().contains(PASSWORD));
        let updated = json_response(
            http.put(format!("{base}/web/api/settings"))
                .header(header::COOKIE, &cookie)
                .header("origin", &base)
                .json(
                    &json!({"searchLimit": 33, "publicPlaylists": true, "networkTimeoutMs": 12345}),
                ),
            StatusCode::OK,
        )
        .await?;
        assert_eq!(updated["settings"]["searchLimit"], 33);
        let key = json_response(
            http.post(format!("{base}/web/api/users/me/api-keys"))
                .header(header::COOKIE, &cookie)
                .header("origin", &base)
                .json(&json!({"label": "集成客户端", "days": 0})),
            StatusCode::CREATED,
        )
        .await?;
        let keys = json_response(
            http.get(format!("{base}/web/api/users/me/api-keys"))
                .header(header::COOKIE, &cookie),
            StatusCode::OK,
        )
        .await?;
        assert!(!keys.to_string().contains(key["apiKey"].as_str().unwrap()));
        json_response(
            http.post(format!("{base}/web/api/auth/logout"))
                .header(header::COOKIE, &cookie)
                .header("origin", &base)
                .json(&json!({})),
            StatusCode::OK,
        )
        .await?;
        let rejected = json_response(
            http.get(format!("{base}/web/api/users"))
                .header(header::COOKIE, &cookie),
            StatusCode::UNAUTHORIZED,
        )
        .await?;
        assert_eq!(rejected["error"]["code"], "unauthorized");
        // 留一个未登出的会话，证明内存会话随宿主重启失效。
        login(&http, &base, "admin", PASSWORD).await
    }
    .await;
    host.shutdown().await?;
    let cookie = result?;
    let mut startup = config(directory.path());
    startup.admin_password.clear();
    let host = Host::start(startup).await?;
    let base = format!("http://{}", host.local_addr());
    let result = async {
        json_response(
            http.get(format!("{base}/web/api/auth/me"))
                .header(header::COOKIE, &cookie),
            StatusCode::UNAUTHORIZED,
        )
        .await?;
        let cookie = login(&http, &base, "admin", PASSWORD).await?;
        let settings = json_response(
            http.get(format!("{base}/web/api/settings"))
                .header(header::COOKIE, cookie),
            StatusCode::OK,
        )
        .await?;
        assert_eq!(settings["settings"]["searchLimit"], 33);
        assert_eq!(settings["settings"]["networkTimeoutMs"], 12345);
        Result::<()>::Ok(())
    }
    .await;
    host.shutdown().await?;
    result
}

#[tokio::test]
async fn 真实_host_sock提供四种认证用户资料及当前启用搜索平台() -> Result<()> {
    let directory = tempfile::Builder::new()
        .prefix("h1-api-")
        .tempdir_in("/tmp")?;
    stage_service(directory.path(), false)?;
    stage(
        directory.path(),
        include_str!("../platform/plugin.json"),
        env!("CARGO_BIN_EXE_fixture-platform"),
        false,
    )?;
    let host = Host::start(config(directory.path())).await?;
    let result = async {
        let token = plugin_token(ready(&host, "fixture-service", None).await?)?;
        let platform_token = plugin_token(ready(&host, "fixture-platform", None).await?)?;
        let api = host_client(directory.path())?;
        let http = client()?;
        let base = format!("http://{}", host.local_addr());
        let admin = login(&http, &base, "admin", PASSWORD).await?;
        let alice = json_response(http.post(format!("{base}/web/api/users")).header(header::COOKIE, &admin).header("origin", &base).json(&json!({"name": "alice", "password": "password"})), StatusCode::CREATED).await?;
        let id = alice["user"]["id"].as_i64().unwrap();
        let cookie = login(&http, &base, "alice", "password").await?;
        let key = json_response(http.post(format!("{base}/web/api/users/me/api-keys")).header(header::COOKIE, &cookie).header("origin", &base).json(&json!({})), StatusCode::CREATED).await?;
        let cases = [
            json!({"method": "password", "username": "alice", "password": "password"}),
            // MD5(password + 空 salt)；非空 salt 的拼接由宿主单元测试覆盖。
            json!({"method": "subsonic-token", "username": "alice", "token": "5f4dcc3b5aa765d61d8327deb882cf99", "salt": ""}),
            json!({"method": "sha256", "username": "alice", "digest": "5e884898da28047151d0e56f8dc6292773603d0d6aabbdd62a11ef721d1542d8"}),
            json!({"method": "api-key", "apiKey": key["apiKey"]}),
        ];
        for request in cases {
            let verified = json_response(capability(&api, &token, Method::POST, "/auth/verify").json(&request), StatusCode::OK).await?;
            assert_eq!(verified["user"], alice["user"]);
        }
        for request in [
            json!({"method": "password", "username": "alice", "password": "wrong"}),
            json!({"method": "subsonic-token", "username": "alice", "token": "00000000000000000000000000000000", "salt": "wrong"}),
            json!({"method": "sha256", "username": "alice", "digest": "0000000000000000000000000000000000000000000000000000000000000000"}),
            json!({"method": "api-key", "apiKey": "wrong"}),
        ] {
            let rejected = json_response(capability(&api, &token, Method::POST, "/auth/verify").json(&request), StatusCode::UNAUTHORIZED).await?;
            assert_eq!(rejected["error"]["code"], "wrong_credentials");
        }
        let user = json_response(capability(&api, &token, Method::POST, "/users/get").json(&json!({"userId": id})), StatusCode::OK).await?;
        assert_eq!(user["user"], alice["user"]);
        let users = json_response(capability(&api, &token, Method::POST, "/users/list").json(&json!({})), StatusCode::OK).await?;
        assert_eq!(users["items"].as_array().unwrap().len(), 2);
        assert!(!users.to_string().contains("password"));
        let forbidden = json_response(capability(&api, &platform_token, Method::POST, "/users/get").json(&json!({"userId": id})), StatusCode::FORBIDDEN).await?;
        assert_eq!(forbidden["error"]["code"], "forbidden");
        let settings = json_response(capability(&api, &platform_token, Method::GET, "/settings"), StatusCode::OK).await?;
        assert_eq!(settings["platforms"], json!([{"id": "fx", "name": "示例平台"}]));
        json_response(http.put(format!("{base}/web/api/settings")).header(header::COOKIE, &admin).header("origin", &base).json(&json!({"searchSources": ["fx"], "searchLimit": 35, "defaultQuality": "flac", "publicPlaylists": true})), StatusCode::OK).await?;
        let settings = json_response(capability(&api, &token, Method::GET, "/settings"), StatusCode::OK).await?;
        assert_eq!(settings["searchLimit"], 35);
        assert_eq!(settings["defaultQuality"], "flac");
        assert_eq!(settings["publicPlaylists"], true);
        host.supervisor().disable("fixture-platform").await?;
        let settings = json_response(capability(&api, &token, Method::GET, "/settings"), StatusCode::OK).await?;
        assert_eq!(settings["platforms"], json!([]));
        Result::<()>::Ok(())
    }.await;
    host.shutdown().await?;
    result
}

#[tokio::test]
async fn 插件设置secret加密保存在数据库而真实进程重启仍可读取配置() -> Result<()> {
    let directory = tempfile::Builder::new()
        .prefix("h1-secret-")
        .tempdir_in("/tmp")?;
    let manifest = stage_service(directory.path(), true)?;
    let host = Host::start(config(directory.path())).await?;
    let result = async {
        let pid = ready(&host, "fixture-service", None).await?;
        host.supervisor()
            .set_settings(
                "fixture-service",
                json!({"greeting": "plugin-private-key"})
                    .as_object()
                    .unwrap()
                    .clone(),
            )
            .await?;
        let db = Db::open(directory.path()).await?;
        let record = db
            .plugins()
            .await?
            .into_iter()
            .find(|record| record.id == "fixture-service")
            .unwrap();
        assert!(!serde_json::to_string(&record.settings)?.contains("plugin-private-key"));
        assert_eq!(
            redact_fields(&manifest.settings, &record.settings)?["greeting"],
            json!({"isSet": true})
        );
        let http = client()?;
        let base = format!("http://{}", host.local_addr());
        let reply =
            json_response(http.get(format!("{base}/demo/rest/echo")), StatusCode::OK).await?;
        assert_eq!(reply["greeting"], "plugin-private-key");
        host.supervisor().restart("fixture-service").await?;
        ready(&host, "fixture-service", Some(pid)).await?;
        let reply =
            json_response(http.get(format!("{base}/demo/rest/echo")), StatusCode::OK).await?;
        assert_eq!(reply["greeting"], "plugin-private-key");
        Result::<()>::Ok(())
    }
    .await;
    host.shutdown().await?;
    result
}

#[tokio::test]
async fn cookie_secure与_csrf同源判断只信任已配置代理() -> Result<()> {
    for trusted in [false, true] {
        let directory = tempfile::Builder::new()
            .prefix("h1-secure-")
            .tempdir_in("/tmp")?;
        let mut startup = config(directory.path());
        startup.trust_proxy = trusted;
        if trusted {
            startup.trusted_proxies = vec!["127.0.0.0/8".parse()?];
        }
        let host = Host::start(startup).await?;
        let result = async {
            let http = client()?;
            let base = format!("http://{}", host.local_addr());
            let origin = if trusted {
                format!("https://{}", host.local_addr())
            } else {
                base.clone()
            };
            let response = http
                .post(format!("{base}/web/api/auth/login"))
                .header("x-forwarded-proto", "https")
                .header("x-forwarded-host", "evil.test")
                .header("origin", &origin)
                .json(&json!({"username": "admin", "password": PASSWORD}))
                .send()
                .await?;
            assert_eq!(response.status(), StatusCode::OK);
            let cookie = response.headers()[header::SET_COOKIE].to_str()?;
            assert_eq!(cookie.contains("; Secure"), trusted);
            let cookie = cookie.split(';').next().unwrap().to_owned();
            let response = http
                .put(format!("{base}/web/api/settings"))
                .header(header::COOKIE, &cookie)
                .header("x-forwarded-proto", "https")
                .header("origin", &origin)
                .json(&json!({"searchLimit": 25}))
                .send()
                .await?;
            assert_eq!(response.status(), StatusCode::OK);
            if trusted {
                let rejected = http
                    .put(format!("{base}/web/api/settings"))
                    .header(header::COOKIE, &cookie)
                    .header("x-forwarded-proto", "https")
                    .header("origin", &base)
                    .json(&json!({"searchLimit": 26}))
                    .send()
                    .await?;
                assert_eq!(rejected.status(), StatusCode::FORBIDDEN);
            }
            Result::<()>::Ok(())
        }
        .await;
        host.shutdown().await?;
        result?;
    }
    Ok(())
}

#[tokio::test]
async fn host_sock失败认证与真实网页登录共用限频并返回_retry_after() -> Result<()> {
    let directory = tempfile::Builder::new()
        .prefix("h1-limit-")
        .tempdir_in("/tmp")?;
    stage_service(directory.path(), false)?;
    let host = Host::start(config(directory.path())).await?;
    let result = async {
        let token = plugin_token(ready(&host, "fixture-service", None).await?)?;
        let api = host_client(directory.path())?;
        for _ in 0..20 {
            json_response(
                capability(&api, &token, Method::POST, "/auth/verify")
                    .json(&json!({"method": "password", "username": "admin", "password": "wrong"})),
                StatusCode::UNAUTHORIZED,
            )
            .await?;
        }
        let http = client()?;
        let base = format!("http://{}", host.local_addr());
        let response = http
            .post(format!("{base}/web/api/auth/login"))
            .header("origin", &base)
            .json(&json!({"username": "admin", "password": PASSWORD}))
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(response.headers().contains_key(header::RETRY_AFTER));
        let body: Value = response.json().await?;
        assert_eq!(body["error"]["code"], "rate_limited");
        assert!(body["error"]["retryAfterMs"].as_u64().unwrap() > 0);
        Result::<()>::Ok(())
    }
    .await;
    host.shutdown().await?;
    result
}
