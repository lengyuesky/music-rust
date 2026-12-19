#![cfg(target_os = "linux")]

//! 经真实宿主和独立服务插件验证封面准备、交付、条件请求和强制公网抓取。

use std::{
    env, fs,
    io::Cursor,
    net::Ipv4Addr,
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::{Result, ensure};
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use lxsc_host::{Host, config::Config, db::Db, plugins::supervisor::PluginState};
use lxsc_proto::{LINUX_AMD64, LINUX_ARM64, Manifest, header};
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    task::JoinHandle,
    time::{sleep, timeout},
};

fn png() -> Vec<u8> {
    let mut output = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(RgbaImage::from_pixel(12, 8, Rgba([40, 80, 120, 255])))
        .write_to(&mut output, ImageFormat::Png)
        .unwrap();
    output.into_inner()
}

fn stage(data_dir: &Path) -> Result<()> {
    let mut manifest: Manifest =
        serde_json::from_str(include_str!("../cover-service/plugin.json"))?;
    manifest.version = env!("CARGO_PKG_VERSION").into();
    manifest.validate()?;
    let target = match env::consts::ARCH {
        "x86_64" => LINUX_AMD64,
        "aarch64" => LINUX_ARM64,
        _ => panic!("缺少测试插件架构"),
    };
    let directory = data_dir.join("plugins/services").join(&manifest.id);
    let entry = directory.join(&manifest.entry[target]);
    fs::create_dir_all(entry.parent().unwrap())?;
    fs::copy(env!("CARGO_BIN_EXE_fixture-cover-service"), &entry)?;
    fs::set_permissions(&entry, fs::Permissions::from_mode(0o755))?;
    fs::write(
        directory.join("plugin.json"),
        serde_json::to_vec(&manifest)?,
    )?;
    Ok(())
}

async fn database(data_dir: &Path) -> Result<Db> {
    let db = Db::open(data_dir).await?;
    let picture = png();
    db.main_write(move |connection| {
        let tx = connection.transaction()?;
        tx.execute_batch("INSERT INTO users(id,name,password_enc,credential_version,is_admin,created_at) VALUES (1,'cover-owner','unused','v1',1,0);")?;
        tx.execute("INSERT INTO playlist_covers(id,user_id,content_type,data,created_at) VALUES ('fixture-cover',1,'image/png',?1,1700000000000)", [&picture])?;
        tx.commit()?;
        Ok(())
    }).await?;
    Ok(db)
}

async fn host(data_dir: &Path, proxy: Option<String>) -> Result<Host> {
    let host = Host::start(Config {
        data_dir: data_dir.to_owned(),
        listen: "127.0.0.1:0".into(),
        admin_password: "cover-fixture-admin-password".into(),
        proxy,
        ..Config::default()
    })
    .await?;
    timeout(Duration::from_secs(15), async {
        loop {
            if host
                .supervisor()
                .status("fixture-cover-service")
                .is_some_and(|status| status.state == PluginState::Ready)
            {
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await?;
    Ok(host)
}

fn client() -> Client {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}

#[tokio::test]
async fn 客户端经服务插件准备票据后由真实宿主输出上传封面() -> Result<()> {
    let directory = tempfile::Builder::new()
        .prefix("h7-cover-")
        .tempdir_in("/tmp")?;
    stage(directory.path())?;
    database(directory.path()).await?;
    let host = host(directory.path(), None).await?;
    let client = client();
    let base = format!("http://{}/coverdemo/rest/cover", host.local_addr());
    let request = json!({"userId":1,"target":{"coverId":"fixture-cover"},"size":3});
    let first = client
        .get(&base)
        .header(header::REQUEST_ID, "forged-client-id")
        .json(&request)
        .send()
        .await?;
    ensure!(
        first.status() == StatusCode::OK,
        "上传封面没有通过真实交付流程"
    );
    assert_eq!(first.headers()["content-type"], "image/png");
    assert_eq!(first.headers()["x-content-type-options"], "nosniff");
    assert!(
        !first
            .headers()
            .keys()
            .any(|name| name.as_str().starts_with("x-lxsc-"))
    );
    let etag = first.headers()["etag"].clone();
    let length = first.headers()["content-length"].clone();
    assert_eq!(image::load_from_memory(&first.bytes().await?)?.width(), 3);
    let head = client
        .request(Method::HEAD, &base)
        .json(&request)
        .send()
        .await?;
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(head.headers()["content-length"], length);
    assert!(head.bytes().await?.is_empty());
    let unchanged = client
        .get(&base)
        .header("if-none-match", format!("W/{}", etag.to_str()?))
        .json(&request)
        .send()
        .await?;
    assert_eq!(unchanged.status(), StatusCode::NOT_MODIFIED);
    assert!(unchanged.bytes().await?.is_empty());
    let missing = client
        .get(&base)
        .header("if-none-match", "*")
        .json(&json!({"userId":1,"target":{"trackId":"tr-wy-missing"}}))
        .send()
        .await?;
    assert_eq!(missing.status(), StatusCode::OK);
    assert_eq!(
        missing.headers()["cache-control"],
        "private, no-store, max-age=0"
    );
    assert!(!missing.bytes().await?.is_empty());
    let unbound = client
        .get(format!("http://{}/rest/cover/unbound", host.local_addr()))
        .json(&request)
        .send()
        .await?;
    assert_eq!(unbound.status(), StatusCode::BAD_REQUEST);
    let error: Value = unbound.json().await?;
    assert_eq!(error["error"]["code"], "bad_request");
    host.shutdown().await?;
    Ok(())
}

struct Proxy(JoinHandle<()>);
impl Drop for Proxy {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn proxy() -> Result<(String, Proxy, Arc<AtomicUsize>)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let address = format!("http://{}", listener.local_addr()?);
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let task = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let count = count.clone();
            tokio::spawn(async move {
                let mut io = BufReader::new(stream);
                let mut line = String::new();
                io.read_line(&mut line).await.unwrap();
                assert!(line.starts_with("CONNECT 1.1.1.1:80 HTTP/1.1"));
                loop {
                    line.clear();
                    io.read_line(&mut line).await.unwrap();
                    if line == "\r\n" {
                        break;
                    }
                }
                io.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                    .await
                    .unwrap();
                let mut head = String::new();
                loop {
                    line.clear();
                    io.read_line(&mut line).await.unwrap();
                    head.push_str(&line);
                    if line == "\r\n" {
                        break;
                    }
                }
                assert!(head.starts_with("GET /picture HTTP/1.1"));
                assert!(
                    !head.contains("range:")
                        && !head.contains("authorization:")
                        && !head.contains("cookie:")
                );
                count.fetch_add(1, Ordering::Relaxed);
                let data = png();
                io.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n",
                        data.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
                io.write_all(&data).await.unwrap();
            });
        }
    });
    Ok((address, Proxy(task), calls))
}

#[tokio::test]
async fn 真实宿主封面抓取经本地代理只交出合成公网目标并缓存缩略图() -> Result<()> {
    let directory = tempfile::Builder::new()
        .prefix("h7-cover-")
        .tempdir_in("/tmp")?;
    stage(directory.path())?;
    let db = database(directory.path()).await?;
    db.set_setting("coverMode", "\"proxy\"").await?;
    db.set_setting("networkAllowPrivate", "true").await?;
    let track = json!({"id":"tr-wy-cover","platform":"wy","key":"cover","name":"测试","artists":[{"name":"测试"}],"album":null,"durationMs":1,"cover":"http://1.1.1.1/picture","qualities":[],"extra":{}}).to_string();
    db.main_write(move |connection| {
        connection.execute("INSERT INTO tracks(id,platform,key,name,artists,duration_ms,json,updated_at) VALUES ('tr-wy-cover','wy','cover','测试','测试',1,?1,0)", [track])?;
        Ok(())
    }).await?;
    let (address, _proxy, calls) = proxy().await?;
    let host = host(directory.path(), Some(address)).await?;
    let client = client();
    let url = format!("http://{}/coverdemo/rest/cover", host.local_addr());
    let request = json!({"userId":1,"target":{"trackId":"tr-wy-cover"},"size":4});
    for _ in 0..2 {
        let response = client
            .get(&url)
            .header("range", "bytes=10-")
            .header("authorization", "client-owned")
            .json(&request)
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["content-type"], "image/png");
        assert_eq!(response.headers()["cache-control"], "private, max-age=900");
        assert_eq!(
            image::load_from_memory(&response.bytes().await?)?.width(),
            4
        );
    }
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    host.shutdown().await?;
    Ok(())
}
