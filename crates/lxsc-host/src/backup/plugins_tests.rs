//! 用恢复后的数据库状态启动真实宿主，核对磁盘插件发现及管理网页视图；不访问外网。
//!
//! 此处只隔离验证恢复后的启动对账，不重复覆盖归档解析与数据库切换。合成插件以标准输入
//! 阻塞并写启动标记，验证实际启动尝试；不伪造协议握手，也不把启动尝试误称为就绪。

#![cfg(target_os = "linux")]

use std::{fs, os::unix::fs::PermissionsExt, path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use http::{StatusCode, header};
use lxsc_proto::{Manifest, PluginKind, Settings};
use reqwest::Client;
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};

use crate::{
    Host,
    config::Config,
    db::{Db, PluginRecord},
    plugins::supervisor::PluginState,
    secret::{SecretBox, encrypt_fields},
};

const PASSWORD: &str = "restore-plugin-admin-password";

fn manifest(id: &str, version: &str) -> Result<Manifest> {
    Ok(serde_json::from_value(json!({
        "id": id, "name": "恢复对账测试服务", "version": version,
        "kind": "service", "protocol": 1, "description": "仅用于离线恢复对账测试",
        "entry": {"linux-amd64": "bin/plugin", "linux-arm64": "bin/plugin"},
        "settings": [
            {"key": "greeting", "label": "问候", "type": "string", "required": false, "default": "本机默认值"},
            {"key": "credential", "label": "密钥", "type": "secret", "required": false, "default": null}
        ],
        "service": {"segment": id, "rootPaths": [], "label": "恢复对账测试"}
    }))?)
}

fn install_local(data_dir: &Path, manifest: &Manifest) -> Result<()> {
    let directory = data_dir.join("plugins/services").join(&manifest.id);
    fs::create_dir_all(directory.join("bin"))?;
    fs::write(directory.join("plugin.json"), serde_json::to_vec(manifest)?)?;
    let executable = directory.join("bin/plugin");
    fs::write(
        &executable,
        b"#!/bin/sh\nprintf '%s\\n' \"$LXSC_PLUGIN_ID\" > started\nIFS= read -r ignored\n",
    )?;
    fs::set_permissions(executable, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

fn restored_record(id: &str, enabled: bool) -> PluginRecord {
    PluginRecord {
        id: id.into(),
        kind: PluginKind::Service,
        version: "1.0.0".into(),
        enabled,
        origin: "upload".into(),
        origin_url: None,
        segment: Some("restored-route".into()),
        root_mount: false,
        settings: Settings::new(),
        installed_at: 11,
        updated_at: 12,
    }
}

async fn start(data_dir: &Path) -> Result<Host> {
    Host::start(Config {
        data_dir: data_dir.to_owned(),
        listen: "127.0.0.1:0".into(),
        admin_password: PASSWORD.into(),
        ..Config::default()
    })
    .await
}

async fn admin(host: &Host) -> Result<(Client, String, String)> {
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()?;
    let base = format!("http://{}", host.local_addr());
    let response = client
        .post(format!("{base}/web/api/auth/login"))
        .header(header::ORIGIN, &base)
        .json(&json!({"username": "admin", "password": PASSWORD}))
        .send()
        .await?;
    ensure!(response.status() == StatusCode::OK, "恢复对账测试登录失败");
    let cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .context("登录响应没有会话 Cookie")?
        .to_str()?
        .split(';')
        .next()
        .context("登录响应的会话 Cookie 为空")?
        .to_owned();
    Ok((client, base, cookie))
}

async fn get(client: &Client, base: &str, cookie: &str, path: &str) -> Result<Value> {
    let response = client
        .get(format!("{base}/web/api{path}"))
        .header(header::COOKIE, cookie)
        .send()
        .await?;
    let status = response.status();
    let value: Value = response.json().await?;
    ensure!(status == StatusCode::OK, "插件读取返回 {status}：{value}");
    Ok(value)
}

async fn started(data_dir: &Path, id: &str) -> Result<()> {
    let marker = data_dir.join("plugins/services").join(id).join("started");
    timeout(Duration::from_secs(5), async {
        loop {
            if fs::read_to_string(&marker).is_ok_and(|value| value.trim() == id) {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .context("插件未产生实际进程启动标记")?;
    Ok(())
}

#[tokio::test]
async fn 恢复登记存在但本机没有目录时保留登记且网页显示清单缺失() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let db = Db::open(directory.path()).await?;
    let record = restored_record("restored-missing", true);
    db.upsert_plugin(&record).await?;
    drop(db);

    let host = start(directory.path()).await?;
    let outcome: Result<()> = async {
        assert!(host.supervisor().status(&record.id).is_none());
        let saved = host.state.db.plugin(&record.id).await?.unwrap();
        assert!(saved.enabled);
        assert_eq!(saved.version, "1.0.0");
        assert_eq!(saved.installed_at, 11);
        assert_eq!(saved.updated_at, 12);

        let (client, base, cookie) = admin(&host).await?;
        let detail = get(
            &client,
            &base,
            &cookie,
            "/plugins/installed/restored-missing",
        )
        .await?;
        assert_eq!(detail["plugin"]["manifestMissing"], true);
        assert_eq!(detail["plugin"]["enabled"], true);
        assert_eq!(detail["plugin"]["state"], "fault");
        assert_eq!(detail["plugin"]["fault"], true);
        assert!(detail["plugin"]["pid"].is_null());
        let list = get(&client, &base, &cookie, "/plugins").await?;
        assert_eq!(list["installedCount"], 1);
        assert_eq!(list["items"][0]["id"], record.id);
        assert_eq!(list["items"][0]["manifestMissing"], true);
        Ok(())
    }
    .await;
    host.shutdown().await?;
    outcome
}

#[tokio::test]
async fn 恢复数据库未登记的本机插件会重新登记默认启用并实际尝试启动() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let local = manifest("local-extra", "2.0.0")?;
    install_local(directory.path(), &local)?;
    let db = Db::open(directory.path()).await?;
    assert!(db.plugins().await?.is_empty());
    drop(db);

    let host = start(directory.path()).await?;
    let outcome: Result<()> = async {
        started(directory.path(), &local.id).await?;
        let saved = host.state.db.plugin(&local.id).await?.unwrap();
        assert!(saved.enabled);
        assert_eq!(saved.version, "2.0.0");
        assert_eq!(saved.origin, "local");
        assert!(saved.origin_url.is_none());
        assert!(saved.settings.is_empty());
        assert_eq!(saved.segment.as_deref(), Some("local-extra"));
        assert!(saved.root_mount);
        let status = host.supervisor().status(&local.id).unwrap();
        assert!(status.enabled);
        assert!(status.pid.is_some());
        assert_eq!(status.version, "2.0.0");

        let (client, base, cookie) = admin(&host).await?;
        let detail = get(&client, &base, &cookie, "/plugins/installed/local-extra").await?;
        assert_eq!(detail["plugin"]["manifestMissing"], false);
        assert_eq!(detail["plugin"]["enabled"], true);
        assert_eq!(detail["plugin"]["origin"], "local");
        assert_eq!(detail["plugin"]["version"], "2.0.0");
        Ok(())
    }
    .await;
    host.shutdown().await?;
    outcome
}

#[tokio::test]
async fn 恢复登记与本机版本不同时使用本机版本但保留启停配置并清除旧故障() -> Result<()> {
    for enabled in [false, true] {
        let directory = tempfile::tempdir_in("/tmp")?;
        let local = manifest("version-drift", "2.0.0")?;
        install_local(directory.path(), &local)?;
        let db = Db::open(directory.path()).await?;
        let secret_box = SecretBox::load(directory.path(), None)?;
        let mut record = restored_record(&local.id, enabled);
        record.settings = encrypt_fields(
            &local.settings,
            json!({"greeting": "备份中的配置", "credential": "备份中的密钥"})
                .as_object()
                .unwrap(),
            &secret_box,
        )?;
        db.upsert_plugin(&record).await?;
        db.set_plugin_fault(&local.id, Some("备份中的旧版本故障"))
            .await?;
        drop(db);

        let host = start(directory.path()).await?;
        let outcome: Result<()> = async {
            if enabled {
                started(directory.path(), &local.id).await?;
            }
            let saved = host.state.db.plugin(&local.id).await?.unwrap();
            assert_eq!(saved.version, "2.0.0");
            assert_eq!(saved.enabled, enabled);
            assert_eq!(saved.settings, record.settings);
            assert_eq!(saved.origin, record.origin);
            assert_eq!(saved.origin_url, record.origin_url);
            assert_eq!(saved.segment, record.segment);
            assert_eq!(saved.root_mount, record.root_mount);
            assert_eq!(saved.installed_at, 11);
            assert!(saved.updated_at > 12);
            assert!(host.state.db.plugin_fault(&local.id).await?.is_none());
            let status = host.supervisor().status(&local.id).unwrap();
            assert_eq!(status.version, "2.0.0");
            assert_eq!(status.enabled, enabled);
            if !enabled {
                assert_eq!(status.state, PluginState::Disabled);
                assert!(status.pid.is_none());
                assert!(
                    !directory
                        .path()
                        .join("plugins/services/version-drift/started")
                        .exists()
                );
            }

            let (client, base, cookie) = admin(&host).await?;
            let detail = get(&client, &base, &cookie, "/plugins/installed/version-drift").await?;
            assert_eq!(detail["plugin"]["version"], "2.0.0");
            assert_eq!(detail["plugin"]["enabled"], enabled);
            assert_eq!(detail["plugin"]["manifestMissing"], false);
            assert_eq!(detail["plugin"]["settings"]["greeting"], "备份中的配置");
            assert_eq!(
                detail["plugin"]["settings"]["credential"],
                json!({"isSet": true})
            );
            assert!(
                !serde_json::to_string(&detail)?.contains("备份中的密钥"),
                "插件视图不得暴露恢复的 secret 明文"
            );
            Ok(())
        }
        .await;
        host.shutdown().await?;
        outcome?;
    }
    Ok(())
}
