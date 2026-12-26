//! 全部夹具由测试构造；本地 HTTP 仅模拟索引/包服务器，不依赖公网。

use std::{fs, io::Write, os::unix::fs::PermissionsExt};

use anyhow::Result;
use axum::{Router, body::Body, routing::get};
use flate2::{Compression, write::GzEncoder};
use lxsc_proto::{
    LINUX_AMD64, LINUX_ARM64, PluginKind,
    host::{StorageGetRequest, StoragePutItem, StoragePutRequest},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tar::{EntryType, Header};
use tokio::sync::Barrier;

use super::*;
use crate::{AppState, plugins::supervisor::PluginState};

fn manifest(id: &str, version: &str) -> Manifest {
    serde_json::from_value(json!({
        "id": id, "name": "安装测试服务", "version": version, "kind": "service", "protocol": 1,
        "description": "不访问公网的合成插件包", "entry": {"linux-amd64": "bin/plugin", "linux-arm64": "bin/plugin"},
        "settings": [
            {"key": "greeting", "label": "问候", "type": "string", "required": false, "default": "默认"},
            {"key": "credential", "label": "密钥", "type": "secret", "required": false, "default": null}
        ],
        "service": {"segment": id, "rootPaths": [], "label": "测试服务"}
    })).unwrap()
}

fn archive(entries: Vec<(&str, EntryType, Vec<u8>)>) -> Vec<u8> {
    let encoder = GzEncoder::new(Vec::new(), Compression::fast());
    let mut builder = tar::Builder::new(encoder);
    for (path, kind, content) in entries {
        let mut header = Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(0o6777);
        header.set_entry_type(kind);
        // 直接写头以构造 tar::Builder::append_path 本来就会拒绝的危险路径。
        let bytes = header.as_mut_bytes();
        bytes[..100].fill(0);
        bytes[..path.len()].copy_from_slice(path.as_bytes());
        header.set_cksum();
        builder.append(&header, &content[..]).unwrap();
    }
    builder.into_inner().unwrap().finish().unwrap()
}
fn package(manifest: &Manifest) -> Vec<u8> {
    archive(vec![
        (
            "plugin.json",
            EntryType::Regular,
            serde_json::to_vec(manifest).unwrap(),
        ),
        ("bin/", EntryType::Directory, vec![]),
        (
            "bin/plugin",
            EntryType::Regular,
            b"#!/bin/sh\nexit 0\n".to_vec(),
        ),
    ])
}
fn unpack_bytes(
    bytes: &[u8],
    target: &str,
    limit: u64,
) -> (tempfile::TempDir, StoreResult<Package>) {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("package.tar.gz");
    fs::write(&file, bytes).unwrap();
    let staging = directory.path().join("staging");
    fs::create_dir(&staging).unwrap();
    let result = archive::unpack_for_target(&file, &staging, target, limit);
    (directory, result)
}
fn assert_rejected(bytes: &[u8]) {
    let (root, result) = unpack_bytes(bytes, LINUX_AMD64, lxsc_proto::PACKAGE_UNPACKED_MAX_BYTES);
    assert!(result.is_err(), "危险/无效包应被拒绝");
    assert_eq!(
        fs::read_dir(root.path().join("staging")).unwrap().count(),
        0,
        "失败后必须删除暂存目录"
    );
}

#[test]
fn 合法归档按本机入口设置执行权限且不沿用危险权限() {
    let (_root, result) = unpack_bytes(
        &package(&manifest("test-aa", "1.0.0")),
        LINUX_AMD64,
        lxsc_proto::PACKAGE_UNPACKED_MAX_BYTES,
    );
    let package = result.unwrap();
    assert_eq!(package.manifest.id, "test-aa");
    assert_eq!(
        fs::metadata(package.directory.path().join("bin/plugin"))
            .unwrap()
            .permissions()
            .mode()
            & 0o7777,
        0o755
    );
    assert_eq!(
        fs::metadata(package.directory.path().join("plugin.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o7777,
        0o644
    );
}
#[test]
fn 绝对路径与点路径及反斜线均不能进入暂存目录() {
    for path in [
        "/outside",
        "../outside",
        "foo/../outside",
        "./plugin.json",
        "foo/./bar",
        "foo//bar",
        "C:/outside",
        "foo\\bar",
    ] {
        assert_rejected(&archive(vec![(path, EntryType::Regular, vec![1])]));
    }
}
#[test]
fn 链接设备管道及扩展条目一律拒绝() {
    for kind in [
        EntryType::Symlink,
        EntryType::Link,
        EntryType::Char,
        EntryType::Block,
        EntryType::Fifo,
        EntryType::GNUSparse,
        EntryType::XHeader,
        EntryType::XGlobalHeader,
        EntryType::GNULongName,
    ] {
        assert_rejected(&archive(vec![("danger", kind, vec![])]));
    }
}
#[test]
fn 重复文件和重复目录不允许覆盖() {
    for kind in [EntryType::Regular, EntryType::Directory] {
        assert_rejected(&archive(vec![
            ("same", kind, vec![]),
            ("same", kind, vec![]),
        ]));
    }
}
#[test]
fn 文件与隐式父目录冲突在两种顺序下均返回无效归档() {
    for (file, nested) in [("a", "a/b"), ("a", "a/b/c"), ("a/b", "a/b/c")] {
        for paths in [[file, nested], [nested, file]] {
            let bytes = archive(
                paths
                    .into_iter()
                    .map(|path| (path, EntryType::Regular, vec![1]))
                    .collect(),
            );
            let (root, result) =
                unpack_bytes(&bytes, LINUX_AMD64, lxsc_proto::PACKAGE_UNPACKED_MAX_BYTES);
            assert!(
                matches!(result, Err(StoreError::Invalid(_))),
                "文件/目录重名必须映射 400 而非底层 I/O 500：{paths:?}"
            );
            assert_eq!(
                fs::read_dir(root.path().join("staging")).unwrap().count(),
                0
            );
        }
    }
}

#[test]
fn 隐式父目录之后仍允许合法显式目录条目() {
    let bytes = archive(vec![
        (
            "plugin.json",
            EntryType::Regular,
            serde_json::to_vec(&manifest("test-aa", "1.0.0")).unwrap(),
        ),
        (
            "bin/plugin",
            EntryType::Regular,
            b"#!/bin/sh\nexit 0\n".to_vec(),
        ),
        ("bin/", EntryType::Directory, vec![]),
    ]);
    let (_root, result) = unpack_bytes(&bytes, LINUX_AMD64, lxsc_proto::PACKAGE_UNPACKED_MAX_BYTES);
    assert!(result.is_ok());
}

#[test]
fn 缺清单与清单目录均拒绝() {
    assert_rejected(&archive(vec![("bin/plugin", EntryType::Regular, vec![1])]));
    assert_rejected(&archive(vec![(
        "plugin.json",
        EntryType::Directory,
        vec![],
    )]));
}
#[test]
fn 清单协议保留标识与错误类型声明均拒绝() {
    let original = manifest("test-aa", "1.0.0");
    for id in ["host", "web", "BadId"] {
        let mut manifest = original.clone();
        manifest.id = id.into();
        assert_rejected(&package(&manifest));
    }
    let mut wrong_protocol = original.clone();
    wrong_protocol.protocol = 2;
    assert_rejected(&package(&wrong_protocol));
    let mut wrong_kind = original;
    wrong_kind.kind = PluginKind::Source;
    assert_rejected(&package(&wrong_kind));
}
#[test]
fn 本机平台必须存在且入口不能指向目录或包外() {
    let mut value = manifest("test-aa", "1.0.0");
    value.entry.remove(LINUX_AMD64);
    assert_rejected(&package(&value));
    for entry in ["bin", "../outside", "bin/../outside", "/outside"] {
        value.entry.insert(LINUX_AMD64.into(), entry.into());
        assert_rejected(&package(&value));
    }
    let (_, result) = unpack_bytes(
        &package(&value),
        LINUX_ARM64,
        lxsc_proto::PACKAGE_UNPACKED_MAX_BYTES,
    );
    // Manifest::validate 也会校验其他架构的入口，不放过包外路径。
    assert!(result.is_err());
}
#[test]
fn 单文件总量与尾随解压炸弹都在小限额下截断() {
    let bytes = archive(vec![("bomb", EntryType::Regular, vec![0; 8192])]);
    let (root, result) = unpack_bytes(&bytes, LINUX_AMD64, 4096);
    assert!(matches!(result, Err(StoreError::Limit(_))));
    assert_eq!(
        fs::read_dir(root.path().join("staging")).unwrap().count(),
        0
    );
    let bytes = archive(vec![
        ("first", EntryType::Regular, vec![0; 3000]),
        ("second", EntryType::Regular, vec![0; 3000]),
    ]);
    assert!(unpack_bytes(&bytes, LINUX_AMD64, 4096).1.is_err());
    let mut bytes = package(&manifest("test-aa", "1.0.0"));
    let mut bomb = GzEncoder::new(Vec::new(), Compression::fast());
    bomb.write_all(&vec![0; 64 * 1024]).unwrap();
    bytes.extend(bomb.finish().unwrap());
    assert!(matches!(
        unpack_bytes(&bytes, LINUX_AMD64, 8192).1,
        Err(StoreError::Limit(_))
    ));
}
#[test]
fn 截断归档与终止块后的隐藏条目不被接受() {
    let mut bytes = package(&manifest("test-aa", "1.0.0"));
    bytes.truncate(bytes.len() - 8);
    assert_rejected(&bytes);
    let mut bytes = package(&manifest("test-aa", "1.0.0"));
    let hidden = archive(vec![("../hidden", EntryType::Regular, vec![0])]);
    bytes.extend(hidden);
    assert_rejected(&bytes);
}
#[test]
fn 索引校验与语义版本更新标记() {
    let bytes = index_json(
        "http://127.0.0.1/plugin",
        &package(&manifest("test-aa", "1.0.0")),
        "test-aa",
        "1.0.0",
    );
    let parsed = index::parse(&serde_json::to_vec(&bytes).unwrap()).unwrap();
    assert_eq!(parsed.index, 1);
    let mut incompatible = parsed.clone();
    incompatible.plugins[0].versions[0].protocol = 2;
    let view = serde_json::to_value(index::view(
        incompatible,
        "http://index.invalid".into(),
        &[],
    ))
    .unwrap();
    assert_eq!(view["plugins"][0]["versions"][0]["compatible"], false);
    assert!(index::newer("1.10.0", "1.9.0"));
    assert!(index::newer("1.0.0", "1.0.0-rc.1"));
    assert!(!index::newer("1.0.0+new", "1.0.0+old"));
    let mut invalid = bytes.clone();
    invalid["plugins"][0]["versions"][0]["sha256"] = json!("abc");
    assert!(index::parse(&serde_json::to_vec(&invalid).unwrap()).is_err());
    let mut invalid = bytes.clone();
    invalid["index"] = json!(2);
    assert!(index::parse(&serde_json::to_vec(&invalid).unwrap()).is_err());
    let mut invalid = bytes;
    invalid["plugins"][0]["versions"][0]["url"] = json!("file:///etc/passwd");
    assert!(index::parse(&serde_json::to_vec(&invalid).unwrap()).is_err());
}
#[test]
fn 包内身份必须与索引声明完全一致() {
    let manifest = manifest("test-aa", "1.0.0");
    assert!(verify_identity(&manifest, "test-aa", PluginKind::Service, "1.0.0").is_ok());
    assert!(verify_identity(&manifest, "test-bb", PluginKind::Service, "1.0.0").is_err());
    assert!(verify_identity(&manifest, "test-aa", PluginKind::Source, "1.0.0").is_err());
    assert!(verify_identity(&manifest, "test-aa", PluginKind::Service, "2.0.0").is_err());
}

fn index_json(url: &str, package: &[u8], id: &str, version: &str) -> Value {
    json!({"index": 1, "plugins": [{"id": id, "kind": "service", "name": "测试服务", "description": "本地索引", "versions": [{
        "version": version, "protocol": 1, "url": url, "sha256": hex::encode(Sha256::digest(package)), "size": package.len()
    }]}]})
}
async fn local_server(
    manifest: &Manifest,
    package: Vec<u8>,
    download_gate: Option<Arc<Barrier>>,
) -> Result<(String, tokio::task::JoinHandle<()>)> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let index = index_json(
        &format!("{base}/plugin"),
        &package,
        &manifest.id,
        &manifest.version,
    );
    let app = Router::new()
        .route(
            "/plugin",
            get(move || {
                let package = package.clone();
                let download_gate = download_gate.clone();
                async move {
                    if let Some(gate) = download_gate {
                        // 先通知测试已收到下载请求，再等并发管理操作完成后发送包。
                        gate.wait().await;
                        gate.wait().await;
                    }
                    package
                }
            }),
        )
        .route(
            "/index",
            get(move || {
                let index = index.clone();
                async move { axum::Json(index) }
            }),
        );
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Ok((base, task))
}
async fn allow_private(state: &AppState) -> Result<()> {
    state
        .settings
        .update(
            json!({"networkAllowPrivate": true})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await?;
    Ok(())
}
fn staging_count(store: &PluginStore) -> usize {
    fs::read_dir(&store.0.staging_dir).unwrap().count()
}

#[tokio::test]
async fn 索引下载强制哈希校验且不匹配不留文件() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let state = AppState::for_test(directory.path()).await;
    allow_private(&state).await?;
    let plugin = manifest("test-aa", "1.0.0");
    let bytes = package(&plugin);
    let (base, server) = local_server(&plugin, bytes.clone(), None).await?;
    let result = state
        .plugin_store
        .download(
            &format!("{base}/plugin"),
            Some((&"0".repeat(64), bytes.len() as u64)),
            None,
        )
        .await;
    assert!(matches!(result, Err(StoreError::Invalid(_))));
    assert_eq!(staging_count(&state.plugin_store), 0);
    let hash = hex::encode(Sha256::digest(&bytes)).to_uppercase();
    let file = state
        .plugin_store
        .download(
            &format!("{base}/plugin"),
            Some((&hash, bytes.len() as u64)),
            None,
        )
        .await?;
    assert_eq!(fs::read(file.path())?, bytes);
    drop(file);
    assert_eq!(staging_count(&state.plugin_store), 0);
    server.abort();
    state.plugin_store.shutdown().await;
    Ok(())
}
#[tokio::test]
async fn 令牌绑定管理员过期与取消均清理目录() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let state = AppState::for_test(directory.path()).await;
    let bytes = package(&manifest("test-aa", "1.0.0"));
    let preview = state
        .plugin_store
        .preview_upload(1, false, Body::from(bytes.clone()))
        .await?;
    assert_eq!(staging_count(&state.plugin_store), 1);
    assert!(
        state
            .plugin_store
            .cancel(2, &preview.confirm_token)
            .await
            .is_err()
    );
    assert_eq!(staging_count(&state.plugin_store), 1);
    state.plugin_store.cancel(1, &preview.confirm_token).await?;
    assert_eq!(staging_count(&state.plugin_store), 0);
    assert!(
        state
            .plugin_store
            .confirm(1, &preview.confirm_token)
            .await
            .is_err()
    );
    let preview = state
        .plugin_store
        .preview_upload(1, false, Body::from(bytes))
        .await?;
    state
        .plugin_store
        .0
        .staging
        .lock()
        .await
        .get_mut(&preview.confirm_token)
        .unwrap()
        .expires = Instant::now() - Duration::from_secs(1);
    assert!(matches!(
        state.plugin_store.confirm(1, &preview.confirm_token).await,
        Err(StoreError::NotFound(_))
    ));
    assert_eq!(staging_count(&state.plugin_store), 0);
    state.plugin_store.shutdown().await;
    Ok(())
}
#[tokio::test]
async fn 确认即消费令牌且新安装启动失败完整清理() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let state = AppState::for_test(directory.path()).await;
    fs::create_dir_all(directory.path().join("run"))?;
    let preview = state
        .plugin_store
        .preview_upload(1, false, Body::from(package(&manifest("test-aa", "1.0.0"))))
        .await?;
    assert!(matches!(
        state.plugin_store.confirm(1, &preview.confirm_token).await,
        Err(StoreError::RolledBack(_))
    ));
    assert!(matches!(
        state.plugin_store.confirm(1, &preview.confirm_token).await,
        Err(StoreError::NotFound(_))
    ));
    assert!(state.db.plugin("test-aa").await?.is_none());
    assert!(state.supervisor.status("test-aa").is_none());
    assert!(!directory.path().join("plugins/services/test-aa").exists());
    assert_eq!(staging_count(&state.plugin_store), 0);
    state.plugin_store.shutdown().await;
    Ok(())
}
#[tokio::test]
async fn 暂存数量有界并自动释放过期配额() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let state = AppState::for_test(directory.path()).await;
    let mut tokens = vec![];
    for suffix in ["aa", "bb", "cc", "dd"] {
        tokens.push(
            state
                .plugin_store
                .preview_upload(
                    1,
                    false,
                    Body::from(package(&manifest(&format!("test-{suffix}"), "1.0.0"))),
                )
                .await?
                .confirm_token,
        );
    }
    assert!(matches!(
        state
            .plugin_store
            .preview_upload(1, false, Body::from(vec![]))
            .await,
        Err(StoreError::Busy)
    ));
    state
        .plugin_store
        .0
        .staging
        .lock()
        .await
        .get_mut(&tokens[0])
        .unwrap()
        .expires = Instant::now() - Duration::from_secs(1);
    let last = state
        .plugin_store
        .preview_upload(1, false, Body::from(package(&manifest("test-ee", "1.0.0"))))
        .await?;
    assert_eq!(staging_count(&state.plugin_store), STAGING_CAPACITY);
    state.plugin_store.cancel(1, &last.confirm_token).await?;
    state.plugin_store.shutdown().await;
    assert_eq!(staging_count(&state.plugin_store), 0);
    Ok(())
}

async fn install_disabled(state: &AppState, manifest: &Manifest) -> Result<PluginRecord> {
    let source = tempfile::NamedTempFile::new()?;
    fs::write(source.path(), package(manifest))?;
    let unpacked = archive::unpack(source.path(), &state.plugin_store.0.staging_dir)?;
    let origin = Origin {
        kind: "local",
        url: None,
    };
    let mut record = state.plugin_store.installed_record(manifest, &origin, None);
    record.enabled = false;
    record.segment = Some("custom".into());
    record.root_mount = false;
    let target = state.plugin_store.installed_directory(&record);
    fs::rename(unpacked.directory.path(), &target)?;
    state.db.upsert_plugin(&record).await?;
    state
        .supervisor
        .install_or_replace(&target, record.clone())
        .await?;
    Ok(record)
}

#[tokio::test]
async fn 省略镜像参数时索引升级和网址预检使用系统镜像并保留原始地址() -> Result<()> {
    // 直连 0 端口会在 DNS 解析前失败，只有经本地镜像才能获取测试数据。
    const INDEX_URL: &str = "https://raw.githubusercontent.com:0/test/index.json";
    const PACKAGE_URL: &str = "https://github.com:0/test/plugin.tar.gz";
    let directory = tempfile::tempdir_in("/tmp")?;
    let state = AppState::for_test(directory.path()).await;
    let store = &state.plugin_store;
    assert_eq!(store.mirror_prefix(None), None);
    assert_eq!(
        store.mirror_prefix(Some(true)).as_deref(),
        Some("https://gh-proxy.org/")
    );
    let old = install_disabled(&state, &manifest("test-aa", "1.0.0")).await?;
    let target = manifest(&old.id, "2.0.0");
    let bytes = package(&target);
    let index = index_json(PACKAGE_URL, &bytes, &target.id, &target.version);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mirror = format!("http://{}/mirror/gh", listener.local_addr()?);
    let app = Router::new()
        .route(
            &format!("/mirror/gh/{INDEX_URL}"),
            get(move || async move { axum::Json(index) }),
        )
        .route(
            &format!("/mirror/gh/{PACKAGE_URL}"),
            get(move || async move { bytes }),
        );
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let settings = json!({"pluginMirrorEnabled": true, "pluginMirrorUrl": mirror});
    state
        .settings
        .update(serde_json::from_value(settings)?)
        .await?;
    assert_eq!(store.mirror_prefix(Some(false)), None);
    assert_eq!(store.mirror_prefix(Some(true)), store.mirror_prefix(None));
    assert!(matches!(
        store.index(Some(INDEX_URL), None).await,
        Err(StoreError::Network(OutboundError::Network(
            lxsc_outbound::Error::PrivateAddress
        )))
    ));
    allow_private(&state).await?;

    let view = store.index(Some(INDEX_URL), None).await?;
    assert_eq!(view.url, INDEX_URL);
    assert_eq!(
        serde_json::to_value(view)?["plugins"][0]["versions"][0]["url"],
        PACKAGE_URL
    );

    let preview = store.preview_url(1, PACKAGE_URL, true, None).await?;
    assert_eq!(preview.plugin.origin_url.as_deref(), Some(PACKAGE_URL));
    store.cancel(1, &preview.confirm_token).await?;

    let request = serde_json::from_value(json!({
        "indexUrl": INDEX_URL, "id": target.id, "version": target.version,
        "upgrade": true, "expectedVersion": old.version
    }))?;
    let installed = store.install_index(request).await?;
    assert_eq!(installed.version, target.version);
    assert_eq!(installed.origin_url.as_deref(), Some(INDEX_URL));
    server.abort();
    store.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn 索引指定预期版本拒绝降级和版本不匹配() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let state = AppState::for_test(directory.path()).await;
    let request = |version: &str, upgrade: bool| {
        json!({
            "indexUrl": "http://127.0.0.1:0/index", "id": "test-aa",
            "version": version, "upgrade": upgrade, "expectedVersion": "1.0.0"
        })
    };
    let mut invalid = request("2.0.0", true);
    invalid["expectedVersion"] = Value::Null;
    assert!(serde_json::from_value::<IndexInstall>(invalid).is_err());
    for (version, upgrade) in [
        ("2.0.0", false),
        ("1.0.0+build", true),
        ("1.0.0-rc.1", true),
    ] {
        let input = serde_json::from_value(request(version, upgrade))?;
        assert!(matches!(
            state.plugin_store.install_index(input).await,
            Err(StoreError::Invalid(_))
        ));
    }
    let input = serde_json::from_value(request("2.0.0", true))?;
    assert!(matches!(
        state.plugin_store.install_index(input).await,
        Err(StoreError::NotFound(_))
    ));
    install_disabled(&state, &manifest("test-aa", "1.0.0+local")).await?;
    let input = serde_json::from_value(request("2.0.0", true))?;
    assert!(matches!(
        state.plugin_store.install_index(input).await,
        Err(StoreError::Conflict(_))
    ));
    state.plugin_store.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn 并发索引升级仅一次成功且省略预期版本仍可手动重装() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let state = AppState::for_test(directory.path()).await;
    allow_private(&state).await?;
    install_disabled(&state, &manifest("test-aa", "1.9.0")).await?;
    let target = manifest("test-aa", "1.10.0");
    let (base, server) = local_server(&target, package(&target), None).await?;
    let mut request = json!({
        "indexUrl": format!("{base}/index"), "id": target.id,
        "version": target.version, "upgrade": true, "expectedVersion": "1.9.0"
    });
    let first = serde_json::from_value(request.clone())?;
    let second = serde_json::from_value(request.clone())?;
    let (first, second) = tokio::join!(
        state.plugin_store.install_index(first),
        state.plugin_store.install_index(second)
    );
    let upgraded = match (first, second) {
        (Ok(record), Err(StoreError::Conflict(_))) | (Err(StoreError::Conflict(_)), Ok(record)) => {
            record
        }
        _ => panic!("预期版本相同的两个升级请求只能有一个成功"),
    };
    assert_eq!(upgraded.version, target.version);
    assert!(!upgraded.enabled);
    request["version"] = json!("1.9.0");
    let stale_repair = serde_json::from_value(request.clone())?;
    assert!(matches!(
        state.plugin_store.install_index(stale_repair).await,
        Err(StoreError::Conflict(_))
    ));
    request["version"] = json!(target.version);
    request["expectedVersion"] = json!(target.version);
    let repaired = state
        .plugin_store
        .install_index(serde_json::from_value(request.clone())?)
        .await?;
    assert_eq!(repaired.version, upgraded.version);
    request.as_object_mut().unwrap().remove("expectedVersion");
    let reinstalled = state
        .plugin_store
        .install_index(serde_json::from_value(request)?)
        .await?;
    assert_eq!(reinstalled.version, upgraded.version);
    assert!(reinstalled.updated_at > repaired.updated_at);
    assert_eq!(staging_count(&state.plugin_store), 0);
    server.abort();
    state.plugin_store.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn 索引升级下载时允许修改挂载且提交时拒绝覆盖变更() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let state = AppState::for_test(directory.path()).await;
    allow_private(&state).await?;
    let old = install_disabled(&state, &manifest("test-aa", "1.0.0")).await?;
    let target = manifest("test-aa", "2.0.0");
    let gate = Arc::new(Barrier::new(2));
    let (base, server) = local_server(&target, package(&target), Some(gate.clone())).await?;
    let request = serde_json::from_value(json!({
        "indexUrl": format!("{base}/index"), "id": target.id,
        "version": target.version, "upgrade": true, "expectedVersion": old.version
    }))?;
    let change_mount = async {
        gate.wait().await;
        let _guard = state.plugin_store.lock_plugin(&old.id).await?;
        let result = state.supervisor.set_mount(&old.id, "changed", false).await;
        gate.wait().await;
        result
    };
    let (install, changed) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(state.plugin_store.install_index(request), change_mount)
    })
    .await?;
    changed?;
    assert!(matches!(install, Err(StoreError::Conflict(_))));
    let saved = state.db.plugin(&old.id).await?.unwrap();
    assert_eq!(saved.version, old.version);
    assert_eq!(saved.segment.as_deref(), Some("changed"));
    assert_eq!(staging_count(&state.plugin_store), 0);
    server.abort();
    state.plugin_store.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn 升级保留设置挂载启用状态与安装时间并清故障() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let state = AppState::for_test(directory.path()).await;
    let old = install_disabled(&state, &manifest("test-aa", "1.0.0")).await?;
    state
        .supervisor
        .set_settings(
            "test-aa",
            json!({"credential": "private-key", "greeting": "保存的配置"})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await?;
    let saved = state.db.plugin("test-aa").await?.unwrap();
    state.db.set_plugin_fault("test-aa", Some("旧故障")).await?;
    let preview = state
        .plugin_store
        .preview_upload(1, true, Body::from(package(&manifest("test-aa", "2.0.0"))))
        .await?;
    let record = state
        .plugin_store
        .confirm(1, &preview.confirm_token)
        .await?;
    assert_eq!(record.version, "2.0.0");
    assert!(!record.enabled);
    assert_eq!(record.segment, old.segment);
    assert_eq!(record.root_mount, old.root_mount);
    assert_eq!(record.settings, saved.settings);
    assert_eq!(record.installed_at, old.installed_at);
    assert_eq!(record.origin, "upload");
    assert!(state.db.plugin_fault("test-aa").await?.is_none());
    assert_eq!(
        state.supervisor.manifest("test-aa").unwrap().version,
        "2.0.0"
    );
    state.plugin_store.shutdown().await;
    Ok(())
}
#[tokio::test]
async fn 目录换入失败恢复旧目录与管理记录() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let state = AppState::for_test(directory.path()).await;
    let old = install_disabled(&state, &manifest("test-aa", "1.0.0")).await?;
    let source = tempfile::NamedTempFile::new()?;
    fs::write(source.path(), package(&manifest("test-aa", "2.0.0")))?;
    let package = archive::unpack(source.path(), &state.plugin_store.0.staging_dir)?;
    fs::remove_dir_all(package.directory.path())?;
    let result = state
        .plugin_store
        .commit(
            package,
            Origin {
                kind: "upload",
                url: None,
            },
            true,
            None,
            state.plugin_store.admit().await?,
        )
        .await;
    assert!(matches!(result, Err(StoreError::RolledBack(_))));
    let restored = state.db.plugin("test-aa").await?.unwrap();
    assert!(same_record(Some(&old), Some(&restored)));
    assert_eq!(
        state.supervisor.manifest("test-aa").unwrap().version,
        "1.0.0"
    );
    assert!(
        state
            .plugin_store
            .installed_directory(&old)
            .join("bin/plugin")
            .is_file()
    );
    state.plugin_store.shutdown().await;
    Ok(())
}
#[tokio::test]
async fn 数据库升级失败回滚并恢复原故障标记() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let state = AppState::for_test(directory.path()).await;
    let old = install_disabled(&state, &manifest("test-aa", "1.0.0")).await?;
    state.db.set_plugin_fault("test-aa", Some("原故障")).await?;
    state.db.main_write(|conn| { conn.execute_batch("CREATE TRIGGER reject_upgrade BEFORE UPDATE ON plugins WHEN NEW.version = '2.0.0' BEGIN SELECT RAISE(ABORT, '模拟写入失败'); END;")?; Ok(()) }).await?;
    let preview = state
        .plugin_store
        .preview_upload(1, true, Body::from(package(&manifest("test-aa", "2.0.0"))))
        .await?;
    assert!(matches!(
        state.plugin_store.confirm(1, &preview.confirm_token).await,
        Err(StoreError::RolledBack(_))
    ));
    assert!(same_record(
        Some(&old),
        state.db.plugin("test-aa").await?.as_ref()
    ));
    assert_eq!(
        state.db.plugin_fault("test-aa").await?.as_deref(),
        Some("原故障")
    );
    assert_eq!(
        state.supervisor.status("test-aa").unwrap().state,
        PluginState::Fault
    );
    state.plugin_store.shutdown().await;
    Ok(())
}
#[tokio::test]
async fn 同标识安装与跨类型目录冲突被拒绝() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let state = AppState::for_test(directory.path()).await;
    install_disabled(&state, &manifest("test-aa", "1.0.0")).await?;
    let bytes = package(&manifest("test-aa", "2.0.0"));
    assert!(matches!(
        state
            .plugin_store
            .preview_upload(1, false, Body::from(bytes.clone()))
            .await,
        Err(StoreError::Conflict(_))
    ));
    fs::create_dir(state.plugin_store.0.root.join("sources/test-aa"))?;
    assert!(matches!(
        state
            .plugin_store
            .preview_upload(1, true, Body::from(bytes))
            .await,
        Err(StoreError::Conflict(_))
    ));
    assert_eq!(staging_count(&state.plugin_store), 0);
    state.plugin_store.shutdown().await;
    Ok(())
}
#[tokio::test]
async fn 同标识并发确认串行且陈旧预检不能覆盖新版本() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let state = AppState::for_test(directory.path()).await;
    install_disabled(&state, &manifest("test-aa", "1.0.0")).await?;
    let first = state
        .plugin_store
        .preview_upload(1, true, Body::from(package(&manifest("test-aa", "2.0.0"))))
        .await?;
    let second = state
        .plugin_store
        .preview_upload(1, true, Body::from(package(&manifest("test-aa", "3.0.0"))))
        .await?;
    let (first, second) = tokio::join!(
        state.plugin_store.confirm(1, &first.confirm_token),
        state.plugin_store.confirm(1, &second.confirm_token)
    );
    assert_eq!(usize::from(first.is_ok()) + usize::from(second.is_ok()), 1);
    assert!(matches!(
        (first, second),
        (Ok(_), Err(StoreError::Conflict(_))) | (Err(StoreError::Conflict(_)), Ok(_))
    ));
    assert_eq!(staging_count(&state.plugin_store), 0);
    state.plugin_store.shutdown().await;
    Ok(())
}
#[tokio::test]
async fn 卸载停止摘槽并按开关保留或清除私有存储和故障() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let state = AppState::for_test(directory.path()).await;
    for clear in [false, true] {
        install_disabled(&state, &manifest("test-aa", "1.0.0")).await?;
        state
            .db
            .set_plugin_fault("test-aa", Some("测试故障"))
            .await?;
        state
            .db
            .storage_put(
                "test-aa",
                StoragePutRequest {
                    items: vec![StoragePutItem {
                        key: "saved".into(),
                        value: json!(42),
                        ttl_ms: None,
                    }],
                },
            )
            .await?;
        state.plugin_store.uninstall("test-aa", clear).await?;
        assert!(state.supervisor.status("test-aa").is_none());
        assert!(state.supervisor.manifest("test-aa").is_none());
        assert!(state.db.plugin("test-aa").await?.is_none());
        assert!(state.db.plugin_fault("test-aa").await?.is_none());
        let storage = state
            .db
            .storage_get(
                "test-aa",
                StorageGetRequest {
                    keys: vec!["saved".into()],
                },
            )
            .await?;
        assert_eq!(storage.items.is_empty(), clear);
        assert!(!directory.path().join("plugins/services/test-aa").exists());
    }
    state.plugin_store.shutdown().await;
    Ok(())
}
#[tokio::test]
async fn 卸载删库失败回滚时不广播removed且保留原监管槽位() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let state = AppState::for_test(directory.path()).await;
    let old = install_disabled(&state, &manifest("test-aa", "1.0.0")).await?;
    let mut events = state.supervisor.subscribe_events();
    state.db.main_write(|connection| {
        connection.execute_batch("CREATE TRIGGER reject_uninstall BEFORE DELETE ON plugins BEGIN SELECT RAISE(ABORT, '模拟卸载删库失败'); END;")?;
        Ok(())
    }).await?;
    assert!(matches!(
        state.plugin_store.uninstall("test-aa", false).await,
        Err(StoreError::RolledBack(_))
    ));
    assert!(same_record(
        Some(&old),
        state.db.plugin("test-aa").await?.as_ref()
    ));
    assert_eq!(
        state.supervisor.status("test-aa").unwrap().state,
        PluginState::Disabled
    );
    assert!(
        state
            .plugin_store
            .installed_directory(&old)
            .join("plugin.json")
            .is_file()
    );
    let mut count = 0;
    while let Ok(event) = events.try_recv() {
        assert_ne!(
            event.state,
            PluginState::Removed,
            "事务回滚不能发出删除实例通知"
        );
        count += 1;
    }
    assert!(count > 0);
    state.plugin_store.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn 卸载成功删库后才广播removed() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let state = AppState::for_test(directory.path()).await;
    install_disabled(&state, &manifest("test-aa", "1.0.0")).await?;
    let mut events = state.supervisor.subscribe_events();
    let uninstall = state.plugin_store.uninstall("test-aa", false);
    let observe = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let event = events.recv().await?;
            if event.state == PluginState::Removed {
                assert!(
                    state.db.plugin("test-aa").await?.is_none(),
                    "Removed 广播时数据库必须已提交卸载"
                );
                return Ok::<_, anyhow::Error>(());
            }
        }
    });
    let (uninstall, observe) = tokio::join!(uninstall, observe);
    uninstall?;
    observe??;
    state.plugin_store.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn 回滚数据库写入也失败时停止插件持久故障并保留恢复目录() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let state = AppState::for_test(directory.path()).await;
    let old = install_disabled(&state, &manifest("test-aa", "1.0.0")).await?;
    state.db.main_write(|conn| {
        conn.execute_batch("CREATE TRIGGER reject_all_updates BEFORE UPDATE ON plugins BEGIN SELECT RAISE(ABORT, '模拟持久写故障'); END;")?;
        Ok(())
    }).await?;
    let preview = state
        .plugin_store
        .preview_upload(1, true, Body::from(package(&manifest("test-aa", "2.0.0"))))
        .await?;
    assert!(matches!(
        state.plugin_store.confirm(1, &preview.confirm_token).await,
        Err(StoreError::Recovery)
    ));
    assert_eq!(
        state.supervisor.status("test-aa").unwrap().state,
        PluginState::Disabled
    );
    assert!(state.db.plugin_fault("test-aa").await?.is_some());
    assert!(
        state
            .plugin_store
            .installed_directory(&old)
            .join("plugin.json")
            .is_file()
    );
    assert_eq!(fs::read_dir(&state.plugin_store.0.backup_dir)?.count(), 1);
    state.plugin_store.shutdown().await;
    assert_eq!(fs::read_dir(&state.plugin_store.0.backup_dir)?.count(), 1);
    Ok(())
}

#[tokio::test]
async fn 清单损坏且没有监管槽位的登记也能热卸载() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let state = AppState::for_test(directory.path()).await;
    let record = install_disabled(&state, &manifest("test-aa", "1.0.0")).await?;
    state.supervisor.remove("test-aa").await?;
    fs::write(
        state
            .plugin_store
            .installed_directory(&record)
            .join("plugin.json"),
        "损坏清单".as_bytes(),
    )?;
    state.plugin_store.uninstall("test-aa", false).await?;
    assert!(state.db.plugin("test-aa").await?.is_none());
    assert!(!state.plugin_store.installed_directory(&record).exists());
    state.plugin_store.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn 同版本重装仍递增更新时间且两种目标入口都可预检() -> Result<()> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let state = AppState::for_test(directory.path()).await;
    let value = manifest("test-aa", "1.0.0");
    let mut previous = install_disabled(&state, &value).await?;
    previous.updated_at = now_ms() + 100;
    let next = state.plugin_store.installed_record(
        &value,
        &Origin {
            kind: "upload",
            url: None,
        },
        Some(&previous),
    );
    assert!(next.updated_at > previous.updated_at);
    for target in [LINUX_AMD64, LINUX_ARM64] {
        let (_root, unpacked) = unpack_bytes(
            &package(&value),
            target,
            lxsc_proto::PACKAGE_UNPACKED_MAX_BYTES,
        );
        assert!(unpacked.is_ok());
    }
    state.plugin_store.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn 重启清理失效暂存而不删除失败回滚备份() -> Result<()> {
    let root = tempfile::tempdir()?;
    fs::create_dir_all(root.path().join("plugins/.staging/package-old"))?;
    fs::create_dir_all(root.path().join("plugins/.backup/transaction-old"))?;
    fs::write(
        root.path().join("plugins/.staging/package-old/content"),
        b"stale",
    )?;
    let (_, staging, backup) = lifecycle::prepare_directories(root.path())?;
    assert_eq!(fs::read_dir(staging)?.count(), 0);
    assert!(backup.join("transaction-old").is_dir());
    Ok(())
}
