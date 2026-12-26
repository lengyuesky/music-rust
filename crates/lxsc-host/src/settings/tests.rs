use super::*;
use crate::AppState;
use lxsc_proto::PlatformCapability;

fn patch(value: Value) -> Settings {
    value.as_object().unwrap().clone()
}

#[test]
fn 默认值与登记键完整且全部通过类型校验() {
    let defaults = SettingsValues::default();
    let value = serde_json::to_value(&defaults).unwrap();
    assert_eq!(
        value,
        json!({
            "searchSources": ["wy", "tx", "kw", "kg", "mg"],
            "streamMode": "redirect", "sourceSelection": "quality", "sourceConcurrency": 3,
            "coverMode": "redirect", "customLyricsURL": "https://api.lrc.cx/lyrics",
            "customCoverURL": "https://api.lrc.cx/cover", "urlCacheTTL": 604800,
            "searchCacheTTL": 600, "defaultQuality": "320k", "showBoards": true,
            "boardSources": ["wy", "tx", "kw", "kg", "mg"], "boardSelections": {},
            "boardLimit": 3, "boardTrackLimit": 30, "artistSongLimit": 30,
            "artistAlbumLimit": 12, "searchLimit": 20, "publicPlaylists": false,
            "serverName": "lxsc", "pluginMirrorEnabled": false, "pluginMirrorUrl": "https://gh-proxy.org/",
            "networkAllowPrivate": false, "networkMaxConcurrent": 8,
            "networkTimeoutMs": 60000, "networkMaxBodyBytes": 67108864,
        })
    );
    let normalized = normalize_patch(patch(value)).unwrap();
    assert_eq!(normalized.len(), KEYS.len());
    for key in KEYS {
        assert!(normalized.contains_key(*key));
    }
    assert_eq!(defaults.network(None), NetworkConfig::default());
}

#[test]
fn 设置拒绝未知键空值错误类型与越界值() {
    for value in [
        json!({"fallbackAPIKey": "已转入插件"}),
        json!({"backup.webdav.password": "已取消"}),
        json!({"debug": true}),
        json!({"searchLimit": null}),
        json!({"searchLimit": "20"}),
        json!({"searchLimit": 0}),
        json!({"searchLimit": 101}),
        json!({"searchLimit": 20.5}),
        json!({"boardLimit": 21}),
        json!({"boardTrackLimit": 101}),
        json!({"artistSongLimit": 101}),
        json!({"artistAlbumLimit": 51}),
        json!({"sourceConcurrency": 11}),
        json!({"sourceConcurrency": -1}),
        json!({"searchCacheTTL": -1}),
        json!({"searchCacheTTL": MAX_CACHE_TTL_SECONDS + 1}),
        json!({"urlCacheTTL": 60}),
        json!({"showBoards": "true"}),
        json!({"publicPlaylists": 1}),
        json!({"streamMode": "unknown"}),
        json!({"coverMode": "force_redirect"}),
        json!({"sourceSelection": "random"}),
        json!({"defaultQuality": "mp3"}),
        json!({"serverName": "   "}),
        json!({"serverName": "a".repeat(201)}),
        json!({"pluginMirrorEnabled": "true"}),
        json!({"pluginMirrorUrl": null}),
        json!({"pluginMirrorUrl": ""}),
        json!({"pluginMirrorUrl": "mirror.example/path"}),
        json!({"pluginMirrorUrl": "ftp://mirror.example"}),
        json!({"pluginMirrorUrl": "https:///mirror.example"}),
        json!({"pluginMirrorUrl": "https://user:pass@mirror.example"}),
        json!({"pluginMirrorUrl": "https://@mirror.example"}),
        json!({"pluginMirrorUrl": "https://mirror.example:0"}),
        json!({"pluginMirrorUrl": "https://mirror.example/?q="}),
        json!({"pluginMirrorUrl": "https://mirror.example/#part"}),
        json!({"pluginMirrorUrl": "https://mirror.example/a b"}),
        json!({"pluginMirrorUrl": "https://mirror.example/%zz"}),
        json!({"pluginMirrorUrl": format!("https://mirror.example/{}", "a".repeat(2048))}),
        json!({"searchSources": "wy,tx"}),
        json!({"boardSources": ["BAD"]}),
        json!({"boardSelections": {"wy": null}}),
        json!({"boardSelections": {"wy": ["0"]}}),
        json!({"boardSelections": {"wy": [""]}}),
        json!({"boardSelections": {"a": []}}),
        json!({"networkAllowPrivate": 1}),
        json!({"networkMaxConcurrent": 0}),
        json!({"networkMaxConcurrent": 257}),
        json!({"networkTimeoutMs": 600001}),
        json!({"networkMaxBodyBytes": 268435457}),
    ] {
        assert!(
            normalize_patch(patch(value.clone())).is_err(),
            "应拒绝 {value}"
        );
    }
}

#[test]
fn 设置归一化音质与有序平台和榜单标识() {
    let values = normalize_patch(patch(json!({
        "defaultQuality": "hires", "searchSources": ["tx", " wy ", "tx", "fx"],
        "boardSelections": {"fx": [" 12 ", "12", "14"]}, "customLyricsURL": " https://api.lrc.cx/lyrics ",
    }))).unwrap();
    assert_eq!(values["defaultQuality"], "flac24bit");
    assert_eq!(values["searchSources"], json!(["tx", "wy", "fx"]));
    assert_eq!(values["boardSelections"], json!({"fx": ["12", "14"]}));
    assert_eq!(values["customLyricsURL"], "https://api.lrc.cx/lyrics");
    for ttl in [-1, 0, 86_400, 604_800, 2_592_000] {
        normalize_patch(patch(json!({"urlCacheTTL": ttl}))).unwrap();
    }
}

#[test]
fn 自定义接口模板不能更改主机或请求字面内网地址() {
    for address in [
        "",
        "https://api.lrc.cx/lyrics",
        "https://example.test/{id}?title={title}",
        "https://example.test/%7BtrackId%7D?album={album}",
    ] {
        assert!(
            validation::validate_template(address).is_ok(),
            "应允许 {address}"
        );
    }
    for address in [
        "ftp://example.test/x",
        "https://user:pass@example.test/x",
        "https://@example.test/x",
        "https://example.test/\nx",
        "https://exam\tple.test/x",
        "https://127.0.0.1/x",
        "http://2130706433/x",
        "https://10.0.0.1/x",
        "http://169.254.169.254/x",
        "https://[::1]/x",
        "https://[::ffff:8.8.8.8]/x",
        "https://[2001:db8::1]/x",
        "https://example.test:8000/x",
        "https://example.test:/x",
        "https://{source}.test/x",
        "https://example.test/{unknown}",
        "https://example.test/?{title}=x",
        "https://example.test/?title={unknown}",
        "https://example.test/x#fragment",
        "https://example.test/%zz",
        " https://example.test/x",
        "https://example.test/x ",
    ] {
        assert!(
            validation::validate_template(address).is_err(),
            "应拒绝 {address}"
        );
    }
}

#[test]
fn 搜索与榜单只返回就绪平台且显式空列表表示关闭() {
    let ready = ["fx", "tx", "wy"].map(|id| PlatformSpec {
        id: id.into(),
        name: format!("平台 {id}"),
        capabilities: vec![PlatformCapability::SearchTracks, PlatformCapability::Track],
    });
    let mut defaults = SettingsValues::default();
    assert_eq!(
        defaults
            .search_platforms(&ready)
            .iter()
            .map(|platform| platform.id.as_str())
            .collect::<Vec<_>>(),
        ["wy", "tx", "fx"]
    );
    defaults.search_sources = vec!["tx".into(), "wy".into()];
    defaults.configured.insert("searchSources".into());
    assert_eq!(
        defaults
            .search_platforms(&ready)
            .iter()
            .map(|platform| platform.id.as_str())
            .collect::<Vec<_>>(),
        ["tx", "wy"]
    );
    defaults.search_sources.clear();
    assert!(defaults.search_platforms(&ready).is_empty());
    defaults.show_boards = false;
    assert!(defaults.board_platforms(&ready).is_empty());
}

#[tokio::test]
async fn 设置提交后发布订阅并以_json文本跨重启保留() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let state = AppState::for_test(dir.path()).await;
    state.db.set_setting("other-domain", "不是 JSON").await?;
    let mut changes = state.settings.subscribe();
    let old = state.settings.snapshot();
    state
        .settings
        .update(patch(json!({
            "searchLimit": 40, "defaultQuality": "flac", "serverName": "音乐宿主",
            "pluginMirrorEnabled": true, "pluginMirrorUrl": " https://MIRROR.example:8443/gh// "
        })))
        .await?;
    changes.changed().await?;
    assert_eq!(changes.borrow_and_update().search_limit, 40);
    assert_eq!(old.search_limit, 20);
    assert!(state.settings.snapshot().is_configured("defaultQuality"));
    assert_eq!(
        state.db.setting("searchLimit").await?.as_deref(),
        Some("40")
    );
    assert_eq!(
        state.db.setting("serverName").await?.as_deref(),
        Some("\"音乐宿主\"")
    );
    drop(state);
    let state = AppState::for_test(dir.path()).await;
    assert_eq!(state.settings.snapshot().default_quality, Quality::Flac);
    assert_eq!(state.settings.snapshot().search_limit, 40);
    let settings = state.settings.snapshot();
    assert!(settings.plugin_mirror_enabled);
    assert_eq!(
        settings.plugin_mirror_url,
        "https://mirror.example:8443/gh/"
    );
    assert_eq!(settings.network(None), old.network(None));
    assert_eq!(
        state.db.setting("other-domain").await?.as_deref(),
        Some("不是 JSON")
    );
    Ok(())
}

#[tokio::test]
async fn 非法补丁和数据库失败均不部分落库或发布() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let state = AppState::for_test(dir.path()).await;
    let changes = state.settings.subscribe();
    assert!(
        state
            .settings
            .update(patch(json!({"searchLimit": 40, "showBoards": "false"})))
            .await
            .is_err()
    );
    assert!(!changes.has_changed()?);
    state.db.main_write_tx(|tx| {
        tx.execute_batch("CREATE TRIGGER reject_search_limit BEFORE INSERT ON settings WHEN NEW.key = 'searchLimit' BEGIN SELECT RAISE(ABORT, '测试写入失败'); END;")?;
        Ok(())
    }).await?;
    assert!(
        state
            .settings
            .update(patch(json!({"artistSongLimit": 40, "searchLimit": 33})))
            .await
            .is_err()
    );
    assert_eq!(state.settings.snapshot().artist_song_limit, 30);
    assert!(state.db.setting("artistSongLimit").await?.is_none());
    assert!(state.db.setting("searchLimit").await?.is_none());
    assert!(!changes.has_changed()?);
    Ok(())
}

#[tokio::test]
async fn 并发设置补丁不会覆盖另一次提交() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let state = AppState::for_test(dir.path()).await;
    let (first, second) = tokio::join!(
        state.settings.update(patch(json!({"searchLimit": 33}))),
        state
            .settings
            .update(patch(json!({"artistAlbumLimit": 20}))),
    );
    first?;
    second?;
    let values = state.settings.snapshot();
    assert_eq!(values.search_limit, 33);
    assert_eq!(values.artist_album_limit, 20);
    Ok(())
}

#[tokio::test]
async fn 运行时平台选择须来自当前就绪插件而空列表可以关闭() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let state = AppState::for_test(dir.path()).await;
    assert!(
        state
            .settings
            .update(patch(json!({"searchSources": ["fx"]})))
            .await
            .is_err()
    );
    assert!(!state.settings.snapshot().is_configured("searchSources"));
    state
        .settings
        .update(patch(
            json!({"searchSources": [], "boardSources": [], "boardSelections": {}}),
        ))
        .await?;
    assert!(state.settings.snapshot().is_configured("searchSources"));
    assert!(state.settings.snapshot().search_sources.is_empty());
    Ok(())
}

#[tokio::test]
async fn 停止时拒绝排队设置写入以免旧请求在重启后迟到落库() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let state = AppState::for_test(dir.path()).await;
    let guard = state.settings.0.write.lock().await;
    let service = state.settings.clone();
    let pending =
        tokio::spawn(async move { service.update(patch(json!({"searchLimit": 55}))).await });
    tokio::task::yield_now().await;
    state.settings.request_stop();
    drop(guard);
    assert!(matches!(pending.await?, Err(SettingsError::Closed)));
    state.settings.shutdown().await;
    assert_eq!(state.settings.snapshot().search_limit, 20);
    assert!(state.db.setting("searchLimit").await?.is_none());
    assert!(matches!(
        state
            .settings
            .update(patch(json!({"searchLimit": 60})))
            .await,
        Err(SettingsError::Closed)
    ));
    Ok(())
}
