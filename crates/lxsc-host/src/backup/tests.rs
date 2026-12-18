//! 真实 HTTP 的恢复往返和权限回归，启动与停止均使用正式宿主生命周期。

use std::{fs, time::Duration};

use anyhow::{Context, Result, ensure};
use axum::body::{Body, to_bytes};
use http::{Method, StatusCode, header};
use reqwest::Client;
use serde_json::{Value, json};
use tower::ServiceExt as _;

use super::{archive, models::*, service::validate_name, types::*};
use crate::{
    AppState, Host,
    config::Config,
    db::{Db, now_ms},
};

#[test]
fn 文件名拒绝穿越与非契约形式() {
    for name in [
        "lxsc-20261215-040000-auto.lxscbak",
        "lxsc-20261215-153012-manual.lxscbak",
        "lxsc-20261215-160501-pre_restore-2.lxscbak",
    ] {
        assert!(validate_name(name).is_ok(), "{name}");
    }
    for name in [
        "../lxsc-20261215-040000-auto.lxscbak",
        "/lxsc-20261215-040000-auto.lxscbak",
        "lxsc-20261215-040000-auto.lxscbak/../secret.key",
        "lxsc-20261215-040000-auto-.lxscbak",
        "lxsc-20261215-040000-auto-中文.lxscbak",
        "lxsc-20261215-040000-other.lxscbak",
        "",
        "lxsc-20261215-040000-auto.lxscbak\0",
        "lxsc-２０２６１２１５-040000-auto.lxscbak",
    ] {
        assert!(validate_name(name).is_err(), "{name}");
    }
}

#[tokio::test]
async fn 远端凭据只以加密形式写入设置且初始化不创建本地备份目录() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let state = AppState::for_test(directory.path()).await;
    assert!(!directory.path().join("backups").exists());
    let view = state
        .backups
        .update_settings(SettingsPatch {
            passphrase: Some("这是默认加密备份口令".into()),
            webdav: Some(WebDavPatch {
                password: Some("webdav-secret-value".into()),
                ..Default::default()
            }),
            s3: Some(S3Patch {
                secret_access_key: Some("s3-secret-value".into()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await?;
    assert!(view.settings.has_passphrase);
    assert!(view.settings.webdav.has_password);
    assert!(view.settings.s3.has_secret_access_key);
    let stored = state.db.setting("backups.settings").await?.unwrap();
    for secret in [
        "这是默认加密备份口令",
        "webdav-secret-value",
        "s3-secret-value",
    ] {
        assert!(!stored.contains(secret));
    }
    state.backups.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn 自动保留不删除手动且恢复前保留三份() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let state = AppState::for_test(directory.path()).await;
    let original = state.backups.create().await?;
    let unpacked = tempfile::tempdir()?;
    let mut manifest = archive::unpack(
        &directory.path().join("backups").join(&original.name),
        unpacked.path(),
    )?;
    for index in 1..=5 {
        manifest.kind = "auto".into();
        manifest.created_at += 1;
        archive::pack(
            unpacked.path(),
            &directory
                .path()
                .join("backups")
                .join(format!("lxsc-20261215-040000-auto-{index}.lxscbak")),
            &manifest,
        )?;
    }
    let view = state
        .backups
        .update_settings(SettingsPatch {
            keep: Some(2),
            ..Default::default()
        })
        .await?;
    assert_eq!(
        view.items.iter().filter(|item| item.kind == "auto").count(),
        2
    );
    assert_eq!(
        view.items
            .iter()
            .filter(|item| item.kind == "manual")
            .count(),
        1
    );
    for _ in 0..5 {
        let plan = state
            .backups
            .prepare(
                1,
                PrepareRequest {
                    target: None,
                    backup: Some(original.name.clone()),
                    upload_id: None,
                    passphrase: None,
                },
            )
            .await?;
        state.backups.cancel(1, plan.token).await?;
    }
    state.backups.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn 下载令牌绑定用户且一次性消费并流式加密() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let state = AppState::for_test(directory.path()).await;
    let entry = state.backups.create().await?;
    assert!(matches!(
        state
            .backups
            .export(1, entry.name.clone(), Some(String::new()))
            .await,
        Err(BackupError::BadRequest(_))
    ));
    let export = state
        .backups
        .export(1, entry.name.clone(), Some("备份下载测试口令".into()))
        .await?;
    let token = export.url.rsplit('/').next().unwrap();
    assert!(matches!(
        state.backups.download(2, token).await,
        Err(BackupError::NotFound)
    ));
    let (filename, body) = state.backups.download(1, token).await?;
    assert!(filename.ends_with("-encrypted.lxscbak"));
    let bytes = to_bytes(body, 16 * 1024 * 1024).await?;
    let mut decrypted = Vec::new();
    super::crypto::decrypt(bytes.as_ref(), &mut decrypted, "备份下载测试口令")?;
    assert_eq!(
        decrypted,
        fs::read(directory.path().join("backups").join(entry.name))?
    );
    assert!(matches!(
        state.backups.download(1, token).await,
        Err(BackupError::NotFound)
    ));
    state.backups.shutdown().await;
    Ok(())
}

async fn login(app: &axum::Router, username: &str, password: &str) -> String {
    let response = app
        .clone()
        .oneshot(
            http::Request::builder()
                .method(Method::POST)
                .uri("/web/api/auth/login")
                .header(header::HOST, "backup.test")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"username": username, "password": password}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .into()
}

#[tokio::test]
async fn 全部备份管理路径仅允许管理员() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let state = AppState::for_test(directory.path()).await;
    state
        .auth
        .create_user(
            "listener".into(),
            "listener-password".into(),
            false,
            lxsc_proto::Quality::K320,
        )
        .await?;
    let app = crate::router::router(state.clone());
    let cookie = login(&app, "listener", "listener-password").await;
    for (method, path, body, content_type) in [
        (Method::GET, "/backups", "", "application/json"),
        (Method::PUT, "/backups/settings", "{}", "application/json"),
        (Method::POST, "/backups", "{}", "application/json"),
        (
            Method::DELETE,
            "/backups/webdav/lxsc-20261215-040000-auto.lxscbak",
            "{}",
            "application/json",
        ),
        (
            Method::POST,
            "/backups/webdav/lxsc-20261215-040000-auto.lxscbak/export",
            "{}",
            "application/json",
        ),
        (
            Method::GET,
            "/backups/downloads/token",
            "",
            "application/json",
        ),
        (
            Method::POST,
            "/backups/restore/upload",
            "",
            "application/octet-stream",
        ),
        (Method::POST, "/backups/export", "{}", "application/json"),
        (
            Method::POST,
            "/backups/restore/prepare",
            "{}",
            "application/json",
        ),
        (
            Method::DELETE,
            "/backups/restore/plans/token",
            "{}",
            "application/json",
        ),
        (
            Method::POST,
            "/backups/restore/confirm",
            "{}",
            "application/json",
        ),
    ] {
        let response = app
            .clone()
            .oneshot(
                http::Request::builder()
                    .method(method)
                    .uri(format!("/web/api{path}"))
                    .header(header::HOST, "backup.test")
                    .header(header::COOKIE, &cookie)
                    .header(header::CONTENT_TYPE, content_type)
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await?;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
    }
    state.backups.shutdown().await;
    Ok(())
}

async fn http_login(host: &Host, client: &Client) -> Result<(String, String)> {
    let base = format!("http://{}", host.local_addr());
    let response = client
        .post(format!("{base}/web/api/auth/login"))
        .header(header::ORIGIN, &base)
        .json(&json!({"username":"admin","password":"backup-e2e-password"}))
        .send()
        .await?;
    ensure!(
        response.status() == StatusCode::OK,
        "登录失败：{}",
        response.status()
    );
    let cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .context("登录缺少 Cookie")?
        .to_str()?
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    Ok((base, cookie))
}

async fn post(
    client: &Client,
    base: &str,
    cookie: &str,
    path: &str,
    body: Value,
    status: StatusCode,
) -> Result<Value> {
    let response = client
        .post(format!("{base}/web/api{path}"))
        .header(header::ORIGIN, base)
        .header(header::COOKIE, cookie)
        .json(&body)
        .send()
        .await?;
    let actual = response.status();
    let body: Value = response.json().await?;
    ensure!(actual == status, "接口 {path} 失败：{actual} {body}");
    Ok(body)
}

#[tokio::test]
async fn 网页备份预检确认并重启后恢复数据且不留下本地恢复前快照() -> Result<()> {
    restore_round_trip(false).await
}

#[tokio::test]
async fn 应用待恢复库迁移失败时回滚并照常启动() -> Result<()> {
    restore_round_trip(true).await
}

async fn restore_round_trip(corrupt: bool) -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let config = Config {
        data_dir: directory.path().into(),
        listen: "127.0.0.1:0".into(),
        admin_password: "backup-e2e-password".into(),
        ..Default::default()
    };
    let host = Host::start(config.clone()).await?;
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(30))
        .build()?;
    let (base, cookie) = http_login(&host, &client).await?;
    host.state
        .db
        .set_setting("backup-test-value", "原值")
        .await?;
    let backup = post(
        &client,
        &base,
        &cookie,
        "/backups",
        json!({}),
        StatusCode::OK,
    )
    .await?;
    host.state
        .db
        .set_setting("backup-test-value", "新值")
        .await?;
    let plan = post(
        &client,
        &base,
        &cookie,
        "/backups/restore/prepare",
        json!({"backup":backup["name"]}),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(plan["summary"]["users"], 1);
    post(
        &client,
        &base,
        &cookie,
        "/backups/restore/confirm",
        json!({"token":plan["token"]}),
        StatusCode::ACCEPTED,
    )
    .await?;
    tokio::time::timeout(Duration::from_secs(5), host.restart_requested()).await?;
    host.shutdown().await?;
    if corrupt {
        let connection =
            rusqlite::Connection::open(directory.path().join("restore/pending/lxsc.db"))?;
        connection.pragma_update(None, "user_version", i64::from(Db::schema_version()) + 1)?;
    }
    let host = Host::start(config.clone()).await?;
    assert_eq!(
        host.state.db.setting("backup-test-value").await?.as_deref(),
        Some(if corrupt { "新值" } else { "原值" })
    );
    let view = host.state.backups.view().await?;
    assert_eq!(view.last_restore.as_ref().unwrap().ok, !corrupt);
    assert!(
        view.last_restore
            .as_ref()
            .unwrap()
            .backup_created_at
            .is_some_and(|value| value > 0)
    );
    assert_eq!(
        view.items
            .iter()
            .filter(|entry| entry.kind == "pre_restore")
            .count(),
        0
    );
    let response = client
        .get(format!("http://{}/web/api/backups", host.local_addr()))
        .header(header::COOKIE, &cookie)
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(!directory.path().join("restore/previous").exists());
    assert!(!directory.path().join("restore/pending").exists());
    host.shutdown().await?;
    // 第三次启动可再次取得同一个目录锁与套接字，验证恢复未遗留运行态。
    Host::start(config).await?.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn 上传需同源且设置严格校验() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let state = AppState::for_test(directory.path()).await;
    let app = crate::router::router(state.clone());
    let cookie = login(&app, "admin", "test-admin-password").await;
    for body in [
        json!({"time":"24:00"}),
        json!({"keep":0}),
        json!({"keep":61}),
        json!({"keep":2.5}),
        json!({"time":"é:0"}),
    ] {
        let response = app
            .clone()
            .oneshot(
                http::Request::builder()
                    .method(Method::PUT)
                    .uri("/web/api/backups/settings")
                    .header(header::HOST, "backup.test")
                    .header(header::COOKIE, &cookie)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    let response = app
        .clone()
        .oneshot(
            http::Request::builder()
                .method(Method::POST)
                .uri("/web/api/backups/restore/upload")
                .header(header::HOST, "backup.test")
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, "http://other.test")
                .header(header::CONTENT_TYPE, "application/octet-stream")
                .body(Body::from([0x1f, 0x8b].to_vec()))?,
        )
        .await?;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    state.backups.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn 上传归档准备后删除原上传且计划绑定用户() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let state = AppState::for_test(directory.path()).await;
    let backup = state.backups.create().await?;
    let bytes = fs::read(directory.path().join("backups").join(backup.name))?;
    let uploaded = state.backups.upload(1, Body::from(bytes)).await?;
    let request = || PrepareRequest {
        target: None,
        backup: None,
        upload_id: Some(uploaded.upload_id.clone()),
        passphrase: None,
    };
    assert!(matches!(
        state.backups.prepare(2, request()).await,
        Err(BackupError::NotFound)
    ));
    let plan = state.backups.prepare(1, request()).await?;
    assert!(plan.expires_at > now_ms());
    assert!(
        !directory
            .path()
            .join("restore/uploads")
            .join(uploaded.upload_id)
            .exists()
    );
    assert!(matches!(
        state.backups.cancel(2, plan.token.clone()).await,
        Err(BackupError::NotFound)
    ));
    state.backups.cancel(1, plan.token).await?;
    state.backups.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn 预检上传_wal模式快照后清除_sqlite副文件并只保留白名单() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let state = AppState::for_test(directory.path()).await;
    let backup = state.backups.create().await?;
    let source = directory.path().join("backups").join(&backup.name);
    let converted = tempfile::tempdir()?;
    let mut manifest = archive::unpack(&source, converted.path())?;
    let database_path = converted.path().join("lxsc.db");
    let database = rusqlite::Connection::open(&database_path)?;
    let mode: String = database.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
    assert_eq!(mode, "wal");
    database.execute("UPDATE users SET password_enc=password_enc", [])?;
    drop(database);
    assert_eq!(&fs::read(&database_path)?[18..20], &[2, 2]);
    assert!(!converted.path().join("lxsc.db-wal").exists());
    manifest.files[0] = archive::file_digest(&database_path)?;
    let package = converted.path().join("wal-snapshot.lxscbak");
    archive::pack(converted.path(), &package, &manifest)?;
    let upload = state
        .backups
        .upload(1, Body::from(fs::read(package)?))
        .await?;
    let plan = state
        .backups
        .prepare(
            1,
            PrepareRequest {
                target: None,
                backup: None,
                upload_id: Some(upload.upload_id),
                passphrase: None,
            },
        )
        .await?;
    let plan_directory = directory.path().join("restore/plans").join(&plan.token);
    let mut names = fs::read_dir(&plan_directory)?
        .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .collect::<std::io::Result<Vec<_>>>()?;
    names.sort();
    assert_eq!(
        names,
        ["lxsc.db", "manifest.json", "metadata.json", "secret.key"]
    );
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(!plan_directory.join(format!("lxsc.db{suffix}")).exists());
    }
    assert_eq!(&fs::read(plan_directory.join("lxsc.db"))?[18..20], &[2, 2]);
    state.backups.cancel(1, plan.token).await?;
    state.backups.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn 无需远端配置即可直接导出明文和加密备份并可重新预检() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let config = Config {
        data_dir: directory.path().into(),
        listen: "127.0.0.1:0".into(),
        admin_password: "backup-e2e-password".into(),
        ..Default::default()
    };
    let host = Host::start(config).await?;
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(30))
        .build()?;
    let (base, cookie) = http_login(&host, &client).await?;
    host.state
        .db
        .set_setting("live-export-marker", "direct-ok")
        .await?;

    // 短口令应被拒绝
    let _ = post(
        &client,
        &base,
        &cookie,
        "/backups/export",
        json!({"passphrase": "short"}),
        StatusCode::BAD_REQUEST,
    )
    .await?;

    // 1. 明文直接导出
    let plain = post(
        &client,
        &base,
        &cookie,
        "/backups/export",
        json!({}),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(plain["encrypted"], false);
    assert!(plain["filename"].as_str().unwrap().ends_with(".lxscbak"));
    assert!(!plain["filename"].as_str().unwrap().contains("-encrypted"));
    let plain_resp = client
        .get(format!("{base}{}", plain["url"].as_str().unwrap()))
        .header(header::COOKIE, &cookie)
        .send()
        .await?;
    assert_eq!(plain_resp.status(), StatusCode::OK);
    let plain_bytes = plain_resp.bytes().await?;
    assert!(!plain_bytes.is_empty());

    // 2. 口令加密直接导出
    let enc = post(
        &client,
        &base,
        &cookie,
        "/backups/export",
        json!({"passphrase": "export-secret-pass"}),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(enc["encrypted"], true);
    assert!(
        enc["filename"]
            .as_str()
            .unwrap()
            .ends_with("-encrypted.lxscbak")
    );
    let enc_resp = client
        .get(format!("{base}{}", enc["url"].as_str().unwrap()))
        .header(header::COOKIE, &cookie)
        .send()
        .await?;
    assert_eq!(enc_resp.status(), StatusCode::OK);
    let enc_bytes = enc_resp.bytes().await?;
    assert!(!enc_bytes.is_empty());

    // 未在本地创建 backups 目录
    assert!(!directory.path().join("backups").exists());

    // 3. 明文和加密产物均可上传并预检通过
    let plain_upload = host
        .state
        .backups
        .upload(1, Body::from(plain_bytes))
        .await?;
    assert!(!plain_upload.encrypted);
    let plain_plan = host
        .state
        .backups
        .prepare(
            1,
            PrepareRequest {
                target: None,
                backup: None,
                upload_id: Some(plain_upload.upload_id),
                passphrase: None,
            },
        )
        .await?;
    assert_eq!(plain_plan.summary.users, 1);
    host.state.backups.cancel(1, plain_plan.token).await?;

    let enc_upload = host.state.backups.upload(1, Body::from(enc_bytes)).await?;
    assert!(enc_upload.encrypted);
    let wrong = host
        .state
        .backups
        .prepare(
            1,
            PrepareRequest {
                target: None,
                backup: None,
                upload_id: Some(enc_upload.upload_id.clone()),
                passphrase: Some("wrong-secret-pass".into()),
            },
        )
        .await;
    assert!(matches!(wrong, Err(BackupError::BadPassphrase)));
    let enc_plan = host
        .state
        .backups
        .prepare(
            1,
            PrepareRequest {
                target: None,
                backup: None,
                upload_id: Some(enc_upload.upload_id),
                passphrase: Some("export-secret-pass".into()),
            },
        )
        .await?;
    assert_eq!(enc_plan.summary.users, 1);
    host.state.backups.cancel(1, enc_plan.token).await?;

    host.shutdown().await?;
    Ok(())
}
