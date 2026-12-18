//! H1 网络下发与 secret 设置的隔离 Unix HTTP 回归测试，不启动外部进程或访问公网。

use super::*;
use axum::{Json, Router, extract::State, response::IntoResponse, routing::post};
use lxsc_proto::{ErrorCode, ErrorResponse, PluginError};
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::net::UnixListener;
use tokio::sync::mpsc;

use crate::{
    secret::redact_fields,
    settings::{SettingsError, SettingsService},
};

type Captured = (String, ConfigureRequest);

async fn ready_plugin(
    supervisor: &Supervisor,
    directory: &Path,
    id: &str,
    capture: mpsc::UnboundedSender<Captured>,
    fail: Arc<AtomicBool>,
) -> Result<JoinHandle<()>> {
    let socket = directory.join(format!("{id}.sock"));
    let listener = UnixListener::bind(&socket)?;
    let context = (id.to_owned(), capture, fail);
    let app = Router::new()
        .route(
            "/v1/configure",
            post(
                |State((id, capture, fail)): State<(
                    String,
                    mpsc::UnboundedSender<Captured>,
                    Arc<AtomicBool>,
                )>,
                 Json(configuration): Json<ConfigureRequest>| async move {
                    capture.send((id, configuration)).unwrap();
                    if fail.load(Ordering::Relaxed) {
                        (
                            http::StatusCode::SERVICE_UNAVAILABLE,
                            Json(ErrorResponse::from(PluginError::new(
                                ErrorCode::Busy,
                                "测试配置失败",
                            ))),
                        )
                            .into_response()
                    } else {
                        http::StatusCode::NO_CONTENT.into_response()
                    }
                },
            ),
        )
        .with_state(context);
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let manifest: Manifest = serde_json::from_value(json!({
        "id": id, "name": "测试服务", "version": "0.1.0", "kind": "service", "protocol": 1,
        "description": "网络配置测试", "entry": {"linux-amd64": "bin/test"},
        "settings": [{"key": "credential", "label": "密钥", "type": "secret", "required": false, "default": null}],
        "service": {"segment": id, "rootPaths": [], "label": "测试服务"},
    }))?;
    let record = PluginRecord {
        id: id.into(),
        kind: PluginKind::Service,
        version: "0.1.0".into(),
        enabled: true,
        origin: "local".into(),
        origin_url: None,
        segment: Some(id.into()),
        root_mount: false,
        settings: Settings::new(),
        installed_at: now_ms(),
        updated_at: now_ms(),
    };
    supervisor.0.db.upsert_plugin(&record).await?;
    supervisor.0.views.write().unwrap().insert(
        id.into(),
        Slot {
            descriptor: Arc::new(Descriptor {
                manifest,
                directory: directory.into(),
                executable: directory.join("unused"),
                socket: socket.clone(),
            }),
            record,
            state: PluginState::Ready,
            pid: None,
            generation: 0,
            last_error: None,
            endpoint: Some(PluginEndpoint::new(socket, random_token(24))?),
            configure: Arc::default(),
        },
    );
    Ok(task)
}

async fn captured(receiver: &mut mpsc::UnboundedReceiver<Captured>) -> Captured {
    tokio::time::timeout(Duration::from_secs(3), receiver.recv())
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn 已保存网络配置在启动装配及变更时发送给全部插件() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let db = Db::open(directory.path()).await?;
    let secret_box = SecretBox::load(directory.path(), None)?;
    let supervisor = Supervisor::new(
        db.clone(),
        secret_box,
        directory.path().join("run"),
        None,
        "info".into(),
        PluginTiming::default(),
    );
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let fail = Arc::new(AtomicBool::new(false));
    let first = ready_plugin(
        &supervisor,
        directory.path(),
        "test-a",
        sender.clone(),
        fail.clone(),
    )
    .await?;
    let second = ready_plugin(&supervisor, directory.path(), "test-b", sender, fail).await?;
    db.save_runtime_settings(json!({"networkAllowPrivate": true, "networkMaxConcurrent": 4, "networkTimeoutMs": 12345, "networkMaxBodyBytes": 123456}).as_object().unwrap().clone()).await?;
    let service =
        SettingsService::load(db, supervisor, Some("http://127.0.0.1:3128".into())).await?;
    let mut ids = BTreeMap::new();
    for _ in 0..2 {
        let (id, configuration) = captured(&mut receiver).await;
        assert!(configuration.network.allow_private);
        assert_eq!(configuration.network.max_concurrent, 4);
        assert_eq!(configuration.network.timeout_ms, 12345);
        assert_eq!(configuration.network.max_body_bytes, 123456);
        assert_eq!(
            configuration.network.proxy.as_deref(),
            Some("http://127.0.0.1:3128")
        );
        ids.insert(id, ());
    }
    assert_eq!(ids.len(), 2);
    service
        .update(
            json!({"networkTimeoutMs": 23456})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await?;
    for _ in 0..2 {
        assert_eq!(captured(&mut receiver).await.1.network.timeout_ms, 23456);
    }
    first.abort();
    second.abort();
    Ok(())
}

#[tokio::test]
async fn 插件secret设置先加密落盘后解密下发且失败的网络下发不谎报回滚() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let db = Db::open(directory.path()).await?;
    let secret_box = SecretBox::load(directory.path(), None)?;
    let supervisor = Supervisor::new(
        db.clone(),
        secret_box.clone(),
        directory.path().join("run"),
        None,
        "info".into(),
        PluginTiming::default(),
    );
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let fail = Arc::new(AtomicBool::new(false));
    let task = ready_plugin(
        &supervisor,
        directory.path(),
        "test-a",
        sender,
        fail.clone(),
    )
    .await?;
    let service = SettingsService::load(db.clone(), supervisor.clone(), None).await?;
    captured(&mut receiver).await;
    supervisor
        .set_settings(
            "test-a",
            json!({"credential": "private-plugin-key"})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await?;
    assert_eq!(
        captured(&mut receiver).await.1.settings["credential"],
        "private-plugin-key"
    );
    let record = db.plugins().await?.pop().unwrap();
    assert!(!serde_json::to_string(&record.settings)?.contains("private-plugin-key"));
    let fields = supervisor
        .record_and_descriptor("test-a")?
        .1
        .manifest
        .settings
        .clone();
    assert_eq!(
        redact_fields(&fields, &record.settings)?["credential"],
        json!({"isSet": true})
    );
    assert_eq!(
        decrypt_fields(&fields, &record.settings, &secret_box)?["credential"],
        "private-plugin-key"
    );
    supervisor.set_settings("test-a", Settings::new()).await?;
    assert_eq!(
        captured(&mut receiver).await.1.settings["credential"],
        "private-plugin-key"
    );
    supervisor
        .set_settings(
            "test-a",
            json!({"credential": null}).as_object().unwrap().clone(),
        )
        .await?;
    assert!(
        !captured(&mut receiver)
            .await
            .1
            .settings
            .contains_key("credential")
    );
    let cleared = db.plugins().await?.pop().unwrap();
    assert_eq!(
        redact_fields(&fields, &cleared.settings)?["credential"],
        json!({"isSet": false})
    );
    fail.store(true, Ordering::Relaxed);
    assert!(matches!(
        service
            .update(
                json!({"networkMaxConcurrent": 9})
                    .as_object()
                    .unwrap()
                    .clone()
            )
            .await,
        Err(SettingsError::Network(_))
    ));
    assert_eq!(service.snapshot().network_max_concurrent, 9);
    assert_eq!(
        db.setting("networkMaxConcurrent").await?.as_deref(),
        Some("9")
    );
    assert_eq!(captured(&mut receiver).await.1.network.max_concurrent, 9);
    task.abort();
    Ok(())
}
