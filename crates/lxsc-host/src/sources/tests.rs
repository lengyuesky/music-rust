use super::*;
use axum::response::IntoResponse;
use lxsc_outbound::{Error as NetworkError, TimeoutPhase};
use lxsc_proto::{Manifest, source::InstanceMeta};
use serde_json::json;
use std::{
    collections::HashMap,
    sync::atomic::{AtomicUsize, Ordering},
};
use tracing::instrument::WithSubscriber;

#[derive(Clone, Default)]
pub(crate) struct DownloadLogs(Arc<Mutex<Vec<u8>>>);
impl std::io::Write for DownloadLogs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl DownloadLogs {
    pub(crate) fn dispatch(&self) -> tracing::Dispatch {
        let logs = self.clone();
        capture_dispatch(
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::WARN)
                .with_ansi(false)
                .without_time()
                .with_target(false)
                .with_writer(move || logs.clone())
                .finish(),
        )
    }
    pub(crate) fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

/// 捕获日志的测试都从这里创建订阅者。tracing-core 只登记了一个订阅者时，首次触发的日志点
/// 只询问当前线程；并行测试若在没有订阅者的线程上先触发，它会被全局缓存为“永不记录”，
/// 捕获方随后丢失事件。常驻一个全量订阅者，使登记总是询问所有订阅者。
pub(crate) fn capture_dispatch(
    subscriber: impl tracing::Subscriber + Send + Sync + 'static,
) -> tracing::Dispatch {
    static RESIDENT: std::sync::LazyLock<tracing::Dispatch> =
        std::sync::LazyLock::new(|| tracing::Dispatch::new(tracing_subscriber::registry()));
    std::sync::LazyLock::force(&RESIDENT);
    tracing::Dispatch::new(subscriber)
}

pub(crate) fn manifest(
    id: &str,
    role: SourceRole,
    single: bool,
    payload: bool,
    required: bool,
) -> Manifest {
    let payload = payload
        .then(|| json!({"label":"测试主体","accept":[".js"],"maxBytes":4096,"urlImport":true}));
    let manifest:Manifest=serde_json::from_value(json!({"id":id,"name":id,"version":"1.0.0","kind":"source","protocol":1,"description":"离线测试音源","entry":{"linux-amd64":"test"},"source":{"role":role,"instances":if single{"single"}else{"multiple"},"instance":{"payload":payload,"fields":[{"key":"apiKey","label":"密钥","type":"secret","required":required,"default":null},{"key":"label","label":"标签","type":"string","required":false,"default":"默认标签"}]}}})).unwrap();
    manifest.validate().unwrap();
    manifest
}

#[derive(Clone)]
pub(crate) struct Plan {
    pub result: Result<MusicUrlResponse, SourceError>,
    pub delay: Duration,
}
impl Plan {
    pub(crate) fn url(url: &str, delay: Duration) -> Self {
        Self {
            result: Ok(MusicUrlResponse {
                url: url.into(),
                quality: None,
            }),
            delay,
        }
    }
    pub(crate) fn error(code: ErrorCode) -> Self {
        Self {
            result: Err(SourceError::new(code, "离线测试错误")),
            delay: Duration::ZERO,
        }
    }
}
#[derive(Default)]
struct MockState {
    plugins: Vec<PluginView>,
    handles: HashMap<(String, String), LoadInstanceRequest>,
    loads: Vec<(String, String)>,
    unloads: Vec<(String, String)>,
    calls: Vec<(String, String, Quality)>,
    plans: HashMap<(String, String, Quality), Plan>,
    reject: Option<String>,
    missing_once: bool,
    load_delay: Duration,
    load_delays: HashMap<String, Duration>,
    capabilities: HashMap<String, Vec<InstanceCapability>>,
    metadata: HashMap<String, InstanceMeta>,
}
pub(crate) struct Mock {
    state: Mutex<MockState>,
    pub in_flight: AtomicUsize,
    pub maximum: AtomicUsize,
}
impl Mock {
    pub(crate) fn new(plugins: Vec<Manifest>) -> Self {
        Self {
            state: Mutex::new(MockState {
                plugins: plugins
                    .into_iter()
                    .map(|manifest| PluginView {
                        manifest,
                        enabled: true,
                        state: PluginState::Ready,
                        epoch: Some(1),
                    })
                    .collect(),
                ..Default::default()
            }),
            in_flight: AtomicUsize::new(0),
            maximum: AtomicUsize::new(0),
        }
    }
    pub(crate) fn plan(&self, plugin: &str, key: &str, quality: Quality, plan: Plan) {
        self.state
            .lock()
            .unwrap()
            .plans
            .insert((plugin.into(), key.into(), quality), plan);
    }
    pub(crate) fn calls(&self) -> Vec<(String, String, Quality)> {
        self.state.lock().unwrap().calls.clone()
    }
    pub(crate) fn capabilities(&self, plugin: &str, platforms: &[&str], qualities: &[Quality]) {
        self.state.lock().unwrap().capabilities.insert(
            plugin.into(),
            platforms
                .iter()
                .map(|p| InstanceCapability {
                    platform: (*p).into(),
                    actions: vec![
                        SourceAction::MusicUrl,
                        SourceAction::Lyric,
                        SourceAction::Pic,
                    ],
                    qualities: qualities.to_vec(),
                })
                .collect(),
        );
    }
    fn meta_name(&self, plugin: &str, name: Option<&str>) {
        self.state.lock().unwrap().metadata.insert(
            plugin.into(),
            InstanceMeta {
                name: name.map(str::to_owned),
                ..Default::default()
            },
        );
    }
    pub(crate) fn restart(&self, plugin: &str) {
        let mut state = self.state.lock().unwrap();
        state.handles.retain(|(p, _), _| p != plugin);
        let p = state
            .plugins
            .iter_mut()
            .find(|p| p.manifest.id == plugin)
            .unwrap();
        p.epoch = Some(p.epoch.unwrap() + 1);
    }
    fn handle(&self, id: &str) -> String {
        self.state
            .lock()
            .unwrap()
            .loads
            .iter()
            .rev()
            .find(|(plugin, _)| plugin == id)
            .unwrap()
            .1
            .clone()
    }
}
struct InFlight<'a>(&'a AtomicUsize);
impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}
#[async_trait]
impl Backend for Mock {
    fn plugins(&self) -> Vec<PluginView> {
        self.state.lock().unwrap().plugins.clone()
    }
    async fn load(
        &self,
        plugin: &str,
        handle: &str,
        input: &LoadInstanceRequest,
    ) -> Result<LoadInstanceResponse, SourceError> {
        let (delay, reject) = {
            let state = self.state.lock().unwrap();
            (
                state
                    .load_delays
                    .get(plugin)
                    .copied()
                    .unwrap_or(state.load_delay),
                state.reject.clone(),
            )
        };
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        if input.payload_b64 == reject && reject.is_some() {
            return Err(SourceError::new(ErrorCode::LoadFailed, "测试装载失败"));
        }
        let mut state = self.state.lock().unwrap();
        state
            .handles
            .insert((plugin.into(), handle.into()), input.clone());
        state.loads.push((plugin.into(), handle.into()));
        let capabilities = state.capabilities.get(plugin).cloned().unwrap_or_else(|| {
            ["wy", "tx"]
                .into_iter()
                .map(|platform| InstanceCapability {
                    platform: platform.into(),
                    actions: vec![
                        SourceAction::MusicUrl,
                        SourceAction::Lyric,
                        SourceAction::Pic,
                    ],
                    qualities: vec![Quality::Flac, Quality::K320, Quality::K128],
                })
                .collect()
        });
        Ok(LoadInstanceResponse {
            meta: state
                .metadata
                .get(plugin)
                .cloned()
                .unwrap_or_else(|| InstanceMeta {
                    name: Some("测试主体".into()),
                    ..Default::default()
                }),
            capabilities,
        })
    }
    async fn unload(&self, plugin: &str, handle: &str) -> Result<(), SourceError> {
        let mut state = self.state.lock().unwrap();
        state.handles.remove(&(plugin.into(), handle.into()));
        state.unloads.push((plugin.into(), handle.into()));
        Ok(())
    }
    async fn music_url(
        &self,
        plugin: &str,
        handle: &str,
        input: &MusicUrlRequest,
    ) -> Result<MusicUrlResponse, SourceError> {
        let plan = {
            let mut state = self.state.lock().unwrap();
            state
                .calls
                .push((plugin.into(), input.track.key.clone(), input.quality));
            if std::mem::take(&mut state.missing_once) {
                return Err(SourceError::new(ErrorCode::InstanceNotLoaded, "句柄已丢失"));
            }
            if !state.handles.contains_key(&(plugin.into(), handle.into())) {
                return Err(SourceError::new(ErrorCode::InstanceNotLoaded, "句柄不存在"));
            }
            state
                .plans
                .get(&(plugin.into(), input.track.key.clone(), input.quality))
                .cloned()
                .unwrap_or_else(|| Plan::error(ErrorCode::NotFound))
        };
        let count = self.in_flight.fetch_add(1, Ordering::AcqRel) + 1;
        self.maximum.fetch_max(count, Ordering::AcqRel);
        let _guard = InFlight(&self.in_flight);
        if !plan.delay.is_zero() {
            tokio::time::sleep(plan.delay).await;
        }
        plan.result
    }
    async fn lyric(
        &self,
        _plugin: &str,
        _handle: &str,
        _input: &TrackMediaRequest,
    ) -> Result<Lyrics, SourceError> {
        Ok(serde_json::from_value(json!({"lyric":"[00:00.00]离线音源歌词"})).unwrap())
    }
    async fn pic(
        &self,
        _plugin: &str,
        _handle: &str,
        _input: &TrackMediaRequest,
    ) -> Result<String, SourceError> {
        Ok("https://media.invalid/cover.png".into())
    }
}

pub(crate) async fn service(
    state: &crate::AppState,
    plugins: Vec<Manifest>,
) -> (Sources, Arc<Mock>) {
    for plugin in &plugins {
        state
            .db
            .upsert_plugin(&crate::db::PluginRecord {
                id: plugin.id.clone(),
                kind: PluginKind::Source,
                version: plugin.version.clone(),
                enabled: true,
                origin: "local".into(),
                origin_url: None,
                segment: None,
                root_mount: false,
                settings: Settings::new(),
                installed_at: now_ms(),
                updated_at: now_ms(),
            })
            .await
            .unwrap();
    }
    let mock = Arc::new(Mock::new(plugins));
    let sources = Sources::assemble(
        state.db.clone(),
        state.secret_box.clone(),
        mock.clone(),
        state.outbound.clone(),
        None,
    )
    .await
    .unwrap();
    (sources, mock)
}
pub(crate) fn track(platform: &str, key: &str) -> Track {
    serde_json::from_value(json!({"platform":platform,"key":key,"name":"测试歌曲","artists":[{"name":"测试歌手"}],"album":null,"durationMs":1000,"cover":null,"qualities":[],"extra":{"key":key}})).unwrap()
}
pub(crate) fn create(plugin: &str, payload: Option<&[u8]>, key: Option<&str>) -> CreateInstance {
    CreateInstance {
        plugin_id: plugin.into(),
        name: plugin.into(),
        enabled: true,
        payload_b64: payload.map(|p| STANDARD.encode(p)),
        fields: key.map_or_else(Settings::new, |key| {
            json!({"apiKey":key}).as_object().unwrap().clone()
        }),
        url: None,
        auto_update: false,
        role: None,
        tier: None,
        dispatch: None,
    }
}

async fn assert_instance_name(sources: &Sources, view: &SourceView, expected: &str) {
    assert_eq!(view.name, expected);
    assert_eq!(sources.record(&view.id).unwrap().name, expected);
    let stored = sources
        .0
        .db
        .source_instance(&view.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.name, expected);
    assert!(!stored.name.is_empty());
    assert_eq!(stored.name, statistics::text(&stored.name, 200));
    assert_eq!(stored.meta, view.meta);
}

#[test]
fn 可选名称清洗去空白和控制字符并限制为200个字符() {
    for raw in ["", " \t\r\n ", "\0\r\n"] {
        assert_eq!(clean_optional_name(raw), None);
    }
    assert_eq!(
        clean_optional_name(" \n长青SVIP\0音源\t "),
        Some("长青SVIP音源".into())
    );
    assert_eq!(
        clean_optional_name(&"源".repeat(230)),
        Some("源".repeat(200))
    );
}

#[tokio::test]
async fn 新建省略或空名称自动识别元数据且自定义别名优先() {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    let (sources, mock) = service(
        &state,
        vec![manifest("normal", SourceRole::Normal, false, true, false)],
    )
    .await;
    mock.meta_name("normal", Some(" \n长青SVIP\0音源\t "));
    for (name, expected) in [
        (None, "长青SVIP音源"),
        (Some(""), "长青SVIP音源"),
        (Some(" \t\r\n "), "长青SVIP音源"),
        (Some("\0\n"), "长青SVIP音源"),
        (Some(" \n管理员\0别名\t "), "管理员别名"),
    ] {
        let mut body = json!({"pluginId":"normal","payloadB64":STANDARD.encode(b"v1")});
        if let Some(name) = name {
            body["name"] = json!(name);
        }
        let input: CreateInstance = serde_json::from_value(body).unwrap();
        if name.is_none() {
            assert!(input.name.is_empty());
        }
        let view = sources.create(input).await.unwrap();
        assert_instance_name(&sources, &view, expected).await;
        assert_eq!(view.meta.name.as_deref(), Some("长青SVIP音源"));
        assert_eq!(
            sources.0.loaded.read().unwrap()[&view.id].record.name,
            expected
        );
    }
    assert_eq!(mock.state.lock().unwrap().loads.len(), 5);
    sources.shutdown().await;
}

#[tokio::test]
async fn 元数据名称缺失或为空时新建和清空名称均回落清洗后的插件名称() {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    let mut plugin = manifest("normal", SourceRole::Normal, false, true, false);
    plugin.name = " \n插件\0默认音源\t ".into();
    let (sources, mock) = service(&state, vec![plugin]).await;
    for meta_name in [None, Some(""), Some(" \t\r\n "), Some("\0\n")] {
        mock.meta_name("normal", meta_name);
        let mut input = create("normal", Some(b"v1"), None);
        input.name.clear();
        let view = sources.create(input).await.unwrap();
        assert_instance_name(&sources, &view, "插件默认音源").await;
        sources
            .update(
                &view.id,
                InstancePatch {
                    name: Some("管理员别名".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let reset = sources
            .update(
                &view.id,
                InstancePatch {
                    name: Some(" \t\r\n ".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_instance_name(&sources, &reset, "插件默认音源").await;
    }
    assert_eq!(mock.state.lock().unwrap().loads.len(), 4);
    sources.shutdown().await;
}

#[tokio::test]
async fn 未配置和等待插件时默认命名且就绪或补齐配置后自动识别() {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    let (sources, mock) = service(
        &state,
        vec![
            manifest("draft", SourceRole::Normal, false, false, true),
            manifest("waiting", SourceRole::Normal, false, true, false),
            manifest("single", SourceRole::Fallback, true, false, false),
        ],
    )
    .await;
    mock.meta_name("draft", Some("草稿音源"));
    mock.meta_name("waiting", Some("等待音源"));
    mock.meta_name("single", Some("唯一实例元数据名称"));
    mock.state.lock().unwrap().plugins[1].enabled = false;
    let mut input = create("draft", None, None);
    input.name.clear();
    let draft = sources.create(input).await.unwrap();
    assert_eq!(draft.state, "unconfigured");
    assert_instance_name(&sources, &draft, "draft").await;
    let waiting = sources
        .create(
            serde_json::from_value(json!({
                "pluginId":"waiting","payloadB64":STANDARD.encode(b"v1")
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(waiting.state, "waiting_plugin");
    assert_instance_name(&sources, &waiting, "waiting").await;
    for view in [&draft, &waiting] {
        let reset = sources
            .update(
                &view.id,
                InstancePatch {
                    name: Some("".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_instance_name(&sources, &reset, &view.name).await;
    }
    assert!(mock.state.lock().unwrap().loads.is_empty());
    mock.state.lock().unwrap().plugins[1].enabled = true;
    sources.ensure_ready().await;
    assert_instance_name(&sources, &sources.view(&waiting.id).unwrap(), "等待音源").await;
    let single = sources
        .list()
        .unwrap()
        .into_iter()
        .find(|plugin| plugin.id == "single")
        .unwrap()
        .instances
        .into_iter()
        .next()
        .unwrap();
    assert_instance_name(&sources, &single, "唯一实例元数据名称").await;
    let configured = sources
        .update(
            &draft.id,
            InstancePatch {
                fields: json!({"apiKey":"测试密钥"}).as_object().unwrap().clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(configured.state, "ready");
    assert_instance_name(&sources, &configured, "草稿音源").await;
    assert_eq!(mock.state.lock().unwrap().loads.len(), 3);
    sources.shutdown().await;
}

#[tokio::test]
async fn patch清空名称未重装使用当前元数据而重装使用新元数据或默认名称() {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    let (sources, mock) = service(
        &state,
        vec![manifest("normal", SourceRole::Normal, false, true, false)],
    )
    .await;
    mock.meta_name("normal", Some("旧主体名称"));
    let mut input = create("normal", Some(b"v1"), None);
    input.name = "管理员别名".into();
    let view = sources.create(input).await.unwrap();
    mock.meta_name("normal", Some("lx-玉宁熙-Pro"));
    let reset = sources
        .update(
            &view.id,
            serde_json::from_value(json!({"name":""})).unwrap(),
        )
        .await
        .unwrap();
    assert_instance_name(&sources, &reset, "旧主体名称").await;
    assert_eq!(mock.state.lock().unwrap().loads.len(), 1);
    for (payload, meta_name, expected) in [
        (b"v2", Some("lx-玉宁熙-Pro"), "lx-玉宁熙-Pro"),
        (b"v3", None, "normal"),
    ] {
        sources
            .update(
                &view.id,
                InstancePatch {
                    name: Some("管理员别名".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        mock.meta_name("normal", meta_name);
        let reset = sources
            .update(
                &view.id,
                InstancePatch {
                    name: Some(" \t\r\n ".into()),
                    payload_b64: Some(STANDARD.encode(payload)),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_instance_name(&sources, &reset, expected).await;
        assert_eq!(
            sources.0.loaded.read().unwrap()[&view.id].record.name,
            expected
        );
    }
    assert_eq!(mock.state.lock().unwrap().loads.len(), 3);
    sources.shutdown().await;
}

#[tokio::test]
async fn 主体更新默认和自动名称跟随而自定义及本次显式名称不被覆盖() {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    let (sources, mock) = service(
        &state,
        vec![manifest("normal", SourceRole::Normal, false, true, false)],
    )
    .await;
    for (initial_name, submitted_name, expected) in [
        ("normal", None, "lx-玉宁熙-Pro"),
        ("", None, "lx-玉宁熙-Pro"),
        ("旧主体名称", None, "lx-玉宁熙-Pro"),
        ("管理员别名", None, "管理员别名"),
        ("", Some(" \n本次\0别名\t "), "本次别名"),
        ("", Some("旧主体名称"), "旧主体名称"),
        ("", Some("normal"), "normal"),
    ] {
        mock.meta_name("normal", Some("旧主体名称"));
        let mut input = create("normal", Some(b"v1"), None);
        input.name = initial_name.into();
        let initial = sources.create(input).await.unwrap();
        let loads = mock.state.lock().unwrap().loads.len();
        mock.meta_name("normal", Some("lx-玉宁熙-Pro"));
        let unchanged = sources
            .update(&initial.id, InstancePatch::default())
            .await
            .unwrap();
        assert_instance_name(&sources, &unchanged, &initial.name).await;
        assert_eq!(mock.state.lock().unwrap().loads.len(), loads);
        let updated = sources
            .update(
                &initial.id,
                InstancePatch {
                    name: submitted_name.map(str::to_owned),
                    payload_b64: Some(STANDARD.encode(b"v2")),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_instance_name(&sources, &updated, expected).await;
        assert_eq!(updated.meta.name.as_deref(), Some("lx-玉宁熙-Pro"));
        assert_eq!(
            sources.0.loaded.read().unwrap()[&updated.id].record.name,
            expected
        );
        assert_eq!(mock.state.lock().unwrap().loads.len(), loads + 1);
    }
    sources.shutdown().await;
}

#[tokio::test]
async fn 自动长名称截为200字符后仍跟随字段重装且无有效新名称时保持原名() {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    let (sources, mock) = service(
        &state,
        vec![manifest("normal", SourceRole::Normal, false, false, false)],
    )
    .await;
    mock.meta_name("normal", Some(&"源".repeat(230)));
    let mut input = create("normal", None, None);
    input.name.clear();
    let initial = sources.create(input).await.unwrap();
    assert_instance_name(&sources, &initial, &"源".repeat(200)).await;
    mock.meta_name("normal", Some(&"新源".repeat(120)));
    let updated = sources
        .update(
            &initial.id,
            InstancePatch {
                fields: json!({"label":"触发重装"}).as_object().unwrap().clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_instance_name(&sources, &updated, &"新源".repeat(100)).await;
    assert_eq!(updated.meta.name.as_ref().unwrap().chars().count(), 240);
    mock.meta_name("normal", None);
    let no_name = sources
        .update(
            &initial.id,
            InstancePatch {
                fields: json!({"label":"再次重装"}).as_object().unwrap().clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(no_name.meta.name.is_none());
    assert_instance_name(&sources, &no_name, &updated.name).await;
    sources.shutdown().await;
}

#[tokio::test]
async fn url检查更新默认和自动名称跟随而自定义别名及失败检查保持原名() {
    use crate::media::probe::tests::{HttpAudio, private_network};
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    private_network(&state.settings).await;
    let (sources, mock) = service(
        &state,
        vec![manifest("normal", SourceRole::Normal, false, true, false)],
    )
    .await;
    let first =
        HttpAudio::start(b"v1".to_vec(), http::StatusCode::OK, http::HeaderMap::new()).await;
    let second =
        HttpAudio::start(b"v2".to_vec(), http::StatusCode::OK, http::HeaderMap::new()).await;
    let bad = HttpAudio::start(
        b"bad".to_vec(),
        http::StatusCode::OK,
        http::HeaderMap::new(),
    )
    .await;
    mock.state.lock().unwrap().reject = Some(STANDARD.encode(b"bad"));
    for (initial_name, expected) in [
        ("normal", "新URL主体名称"),
        ("", "新URL主体名称"),
        ("管理员别名", "管理员别名"),
    ] {
        mock.meta_name("normal", Some("旧URL主体名称"));
        let mut input = create("normal", None, None);
        input.name = initial_name.into();
        input.url = Some(first.url.clone());
        input.auto_update = true;
        let initial = sources.create(input).await.unwrap();
        let old_handle = mock.handle("normal");
        let loads = mock.state.lock().unwrap().loads.len();
        mock.meta_name("normal", Some("新URL主体名称"));
        let unchanged = sources.check_update(&initial.id).await.unwrap();
        assert_eq!(unchanged.update_result.as_deref(), Some("unchanged"));
        assert_instance_name(&sources, &unchanged, &initial.name).await;
        let changed_url = sources
            .update(
                &initial.id,
                InstancePatch {
                    url: Some(second.url.clone()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_instance_name(&sources, &changed_url, &initial.name).await;
        assert_eq!(mock.state.lock().unwrap().loads.len(), loads);
        assert_eq!(mock.handle("normal"), old_handle);
        let updated = sources.check_update(&initial.id).await.unwrap();
        assert_eq!(updated.update_result.as_deref(), Some("updated"));
        assert_instance_name(&sources, &updated, expected).await;
        assert_eq!(updated.meta.name.as_deref(), Some("新URL主体名称"));
        assert_eq!(
            sources.0.loaded.read().unwrap()[&updated.id].record.name,
            expected
        );
        assert_eq!(mock.state.lock().unwrap().loads.len(), loads + 1);
        let good_handle = mock.handle("normal");
        sources
            .update(
                &initial.id,
                InstancePatch {
                    url: Some(bad.url.clone()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let failed = sources.check_update(&initial.id).await.unwrap();
        assert_eq!(failed.update_result.as_deref(), Some("failed"));
        assert_instance_name(&sources, &failed, expected).await;
        assert_eq!(failed.meta, updated.meta);
        assert_eq!(mock.handle("normal"), good_handle);
    }
    sources.shutdown().await;
}

const NAME_SECRET: &str = "api 密钥";
const SECRET_META_NAMES: [&str; 4] = [
    "音源-api 密钥",
    "音源-api%20%E5%AF%86%E9%92%A5",
    "音源-api+%E5%AF%86%E9%92%A5",
    "音源-api \0密钥",
];

#[tokio::test]
async fn 新建自动名称先脱敏元数据且不泄露明文编码或清洗后出现的密钥() {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    let (sources, mock) = service(
        &state,
        vec![manifest("normal", SourceRole::Normal, false, true, false)],
    )
    .await;
    for meta_name in SECRET_META_NAMES {
        mock.meta_name("normal", Some(meta_name));
        let mut input = create("normal", Some(b"v1"), Some(NAME_SECRET));
        input.name.clear();
        let view = sources.create(input).await.unwrap();
        assert!(view.meta.name.is_none());
        assert_instance_name(&sources, &view, "normal").await;
        assert_eq!(
            sources.0.loaded.read().unwrap()[&view.id].record.name,
            "normal"
        );
        assert!(!serde_json::to_string(&view).unwrap().contains(NAME_SECRET));
    }
    let mut custom = create("normal", Some(b"v1"), Some(NAME_SECRET));
    custom.name = "管理员别名".into();
    let view = sources.create(custom).await.unwrap();
    assert!(view.meta.name.is_none());
    assert_instance_name(&sources, &view, "管理员别名").await;
    sources.shutdown().await;
}

#[tokio::test]
async fn patch恢复自动名称和检查更新均只使用脱敏后的新元数据() {
    use crate::media::probe::tests::{HttpAudio, private_network};
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    private_network(&state.settings).await;
    let (sources, mock) = service(
        &state,
        vec![manifest("normal", SourceRole::Normal, false, true, false)],
    )
    .await;
    let first =
        HttpAudio::start(b"v1".to_vec(), http::StatusCode::OK, http::HeaderMap::new()).await;
    let second =
        HttpAudio::start(b"v2".to_vec(), http::StatusCode::OK, http::HeaderMap::new()).await;
    for meta_name in SECRET_META_NAMES {
        for (check_url, submitted_name, expected) in [
            (false, None, "旧安全名称"),
            (false, Some(""), "normal"),
            (true, None, "旧安全名称"),
        ] {
            mock.meta_name("normal", Some("旧安全名称"));
            let mut input = create("normal", (!check_url).then_some(b"v1"), Some(NAME_SECRET));
            input.name.clear();
            input.url = check_url.then(|| first.url.clone());
            let initial = sources.create(input).await.unwrap();
            assert_instance_name(&sources, &initial, "旧安全名称").await;
            mock.meta_name("normal", Some(meta_name));
            let view = if check_url {
                sources
                    .update(
                        &initial.id,
                        InstancePatch {
                            url: Some(second.url.clone()),
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap();
                sources.check_update(&initial.id).await.unwrap()
            } else {
                sources
                    .update(
                        &initial.id,
                        InstancePatch {
                            name: submitted_name.map(str::to_owned),
                            payload_b64: Some(STANDARD.encode(b"v2")),
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap()
            };
            assert!(view.meta.name.is_none());
            assert_instance_name(&sources, &view, expected).await;
            assert_eq!(
                sources.0.loaded.read().unwrap()[&view.id].record.name,
                expected
            );
            assert!(!serde_json::to_string(&view).unwrap().contains(NAME_SECRET));
        }
    }
    sources.shutdown().await;
}

#[tokio::test]
async fn 实例增删改加密脱敏且新内容验证失败保留旧句柄() {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    let (sources, mock) = service(
        &state,
        vec![manifest("normal", SourceRole::Normal, false, true, false)],
    )
    .await;
    let first = sources
        .create(create("normal", Some(b"good"), Some("私密值")))
        .await
        .unwrap();
    assert_eq!(first.fields["apiKey"], json!({"isSet":true}));
    let persisted = state.db.source_instance(&first.id).await.unwrap().unwrap();
    assert_ne!(persisted.fields["apiKey"], json!("私密值"));
    assert!(!serde_json::to_string(&first).unwrap().contains("私密值"));
    let old_handle = mock.handle("normal");
    mock.state.lock().unwrap().reject = Some(STANDARD.encode(b"bad"));
    assert_eq!(
        sources
            .update(
                &first.id,
                InstancePatch {
                    payload_b64: Some(STANDARD.encode(b"bad")),
                    ..Default::default()
                }
            )
            .await
            .err()
            .unwrap()
            .0
            .code,
        ErrorCode::LoadFailed
    );
    assert_eq!(
        sources.record(&first.id).unwrap().payload.as_deref(),
        Some(b"good".as_slice())
    );
    assert_eq!(
        sources.0.loaded.read().unwrap()[&first.id].handle,
        old_handle
    );
    sources
        .update(
            &first.id,
            InstancePatch {
                name: Some("改名".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(mock.handle("normal"), old_handle);
    sources
        .update(
            &first.id,
            InstancePatch {
                fields: json!({"label":"改标签"}).as_object().unwrap().clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let next = mock.handle("normal");
    assert_ne!(next, old_handle);
    assert_eq!(
        mock.state.lock().unwrap().handles[&("normal".into(), next.clone())].fields["apiKey"],
        json!("私密值")
    );
    assert!(
        mock.state
            .lock()
            .unwrap()
            .unloads
            .iter()
            .any(|(_, h)| h == &old_handle)
    );
    sources
        .update(
            &first.id,
            InstancePatch {
                fields: json!({"apiKey":null}).as_object().unwrap().clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        sources.view(&first.id).unwrap().fields["apiKey"],
        json!({"isSet":false})
    );
    sources.delete(&first.id).await.unwrap();
    assert!(state.db.source_instance(&first.id).await.unwrap().is_none());
    assert!(sources.0.loaded.read().unwrap().is_empty());
    sources.shutdown().await;
}

#[tokio::test]
async fn 唯一实例缺必填字段不阻塞且补齐后装载并可恢复重启() {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    let (sources, mock) = service(
        &state,
        vec![manifest("single", SourceRole::Fallback, true, false, true)],
    )
    .await;
    sources.ensure_ready().await;
    let first = sources.list().unwrap().remove(0).instances.remove(0);
    assert_eq!(first.state, "unconfigured");
    assert!(mock.state.lock().unwrap().loads.is_empty());
    sources.ensure_ready().await;
    assert_eq!(
        sources.view(&first.id).unwrap().updated_at,
        first.updated_at
    );
    assert_eq!(
        sources
            .create(create("single", None, Some("第二实例")))
            .await
            .err()
            .unwrap()
            .0
            .code,
        ErrorCode::Conflict
    );
    sources
        .update(
            &first.id,
            InstancePatch {
                fields: json!({"apiKey":"测试密钥"}).as_object().unwrap().clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let handle = mock.handle("single");
    let key = sources.cache_key();
    mock.restart("single");
    sources.ensure_ready().await;
    assert_ne!(mock.handle("single"), handle);
    assert_eq!(sources.cache_key(), key);
    sources.shutdown().await;
}

#[tokio::test]
async fn 句柄丢失仅重装重试一次且明文与编码密钥地址都拒绝并计强失败() {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    let (sources, mock) = service(
        &state,
        vec![manifest("normal", SourceRole::Normal, false, false, false)],
    )
    .await;
    sources
        .create(create("normal", None, Some("api 密钥")))
        .await
        .unwrap();
    let candidate = sources
        .candidates("wy", SourceAction::MusicUrl, SourceRole::Normal)
        .remove(0);
    let track = track("wy", "a");
    mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::url("https://media.invalid/a.mp3", Duration::ZERO),
    );
    mock.state.lock().unwrap().missing_once = true;
    assert!(
        sources
            .music_url(&candidate, &track, Quality::K320)
            .await
            .is_ok()
    );
    assert_eq!(mock.calls().len(), 2);
    assert_eq!(
        sources
            .call_statistics(&candidate.id, 1)
            .unwrap()
            .total
            .attempts,
        2
    );
    assert_eq!(mock.state.lock().unwrap().loads.len(), 2);
    for url in [
        "https://media.invalid/a?key=api%20%E5%AF%86%E9%92%A5",
        "https://media.invalid/a?key=api+%E5%AF%86%E9%92%A5",
    ] {
        mock.plan("normal", "a", Quality::K320, Plan::url(url, Duration::ZERO));
        assert_eq!(
            sources
                .music_url(&candidate, &track, Quality::K320)
                .await
                .err()
                .unwrap()
                .0
                .code,
            ErrorCode::InvalidResponse
        );
    }
    assert!(url_contains_secret(
        "https://media.invalid/api 密钥",
        &json!({"apiKey":"api 密钥"}).as_object().unwrap().clone(),
        &manifest("normal", SourceRole::Normal, false, false, false)
            .source
            .unwrap()
            .instance
            .fields
    ));
    assert!(
        sources
            .schedule(&candidate.id)
            .unwrap()
            .iter()
            .any(|s| s.action == "musicUrl" && s.failed == 2)
    );
    sources.shutdown().await;
}

#[tokio::test]
async fn 元数据回落注入动作且内容变化清空调度持久化() {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    let (sources, _) = service(
        &state,
        vec![manifest("normal", SourceRole::Normal, false, false, false)],
    )
    .await;
    let instance = sources.create(create("normal", None, None)).await.unwrap();
    let track = track("wy", "a");
    assert!(
        sources
            .lyric(&track)
            .await
            .unwrap()
            .unwrap()
            .lyric
            .contains("离线")
    );
    assert_eq!(
        sources.pic(&track).await.unwrap().as_deref(),
        Some("https://media.invalid/cover.png")
    );
    let candidate = sources
        .candidates("wy", SourceAction::MusicUrl, SourceRole::Normal)
        .remove(0);
    sources.report_media(&candidate, "wy", false, -1);
    sources.flush_schedules().await;
    assert_eq!(state.db.source_schedules().await.unwrap().len(), 1);
    sources
        .update(
            &instance.id,
            InstancePatch {
                fields: json!({"label":"新内容"}).as_object().unwrap().clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(state.db.source_schedules().await.unwrap().is_empty());
    assert!(sources.schedule(&instance.id).unwrap().is_empty());
    sources.report_media(&candidate, "wy", false, -1);
    assert!(sources.schedule(&instance.id).unwrap().is_empty());
    sources.shutdown().await;
}

#[tokio::test]
async fn 空调度清理持久行且重启不恢复空行() {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    let manifests = vec![
        manifest("fallback", SourceRole::Fallback, false, true, false),
        manifest("normal", SourceRole::Normal, false, false, false),
    ];
    let (sources, _) = service(&state, manifests.clone()).await;

    // fallback 内容指纹变化会重置调度，但没有任何调度状态时不得写入空行。
    let fallback = sources
        .create(create("fallback", Some(b"v1"), None))
        .await
        .unwrap();
    sources
        .update(
            &fallback.id,
            InstancePatch {
                fields: json!({"label":"新内容"}).as_object().unwrap().clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    sources.flush_schedules().await;
    assert!(state.db.source_schedules().await.unwrap().is_empty());

    // normal 有样本时仍然持久化；重置后删除该行。
    let normal = sources.create(create("normal", None, None)).await.unwrap();
    let candidate = sources
        .candidates("wy", SourceAction::MusicUrl, SourceRole::Normal)
        .into_iter()
        .find(|candidate| candidate.id == normal.id)
        .unwrap();
    sources.report_media(&candidate, "wy", false, -1);
    sources.flush_schedules().await;
    let stored = state.db.source_schedules().await.unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].0, normal.id);

    sources.reset_schedule(&normal.id).await.unwrap();
    assert!(state.db.source_schedules().await.unwrap().is_empty());
    assert!(sources.schedule(&normal.id).unwrap().is_empty());
    sources.shutdown().await;

    // 重启只登记实例指纹；没有持久行时调度保持为空。
    let (restored, _) = service(&state, manifests).await;
    assert!(restored.schedule(&normal.id).unwrap().is_empty());
    assert!(state.db.source_schedules().await.unwrap().is_empty());
    restored.shutdown().await;
}

#[tokio::test]
async fn 取消编辑等待仍完整提交候选与卸载旧句柄() {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    let (sources, mock) = service(
        &state,
        vec![manifest("normal", SourceRole::Normal, false, true, false)],
    )
    .await;
    let instance = sources
        .create(create("normal", Some(b"a"), None))
        .await
        .unwrap();
    let handle = mock.handle("normal");
    mock.state.lock().unwrap().load_delay = Duration::from_millis(80);
    let service = sources.clone();
    let id = instance.id.clone();
    let task = tokio::spawn(async move {
        service
            .update(
                &id,
                InstancePatch {
                    payload_b64: Some(STANDARD.encode(b"b")),
                    ..Default::default()
                },
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    task.abort();
    let _ = task.await;
    sources.0.tasks.close();
    sources.0.tasks.wait().await;
    assert_eq!(
        sources.record(&instance.id).unwrap().payload.as_deref(),
        Some(b"b".as_slice())
    );
    assert_ne!(mock.handle("normal"), handle);
    assert!(
        mock.state
            .lock()
            .unwrap()
            .unloads
            .iter()
            .any(|(_, h)| h == &handle)
    );
    sources.shutdown().await;
}

async fn recover_persisted_instances(single: bool) {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    let (sources, mock) = service(
        &state,
        vec![manifest("recover", SourceRole::Normal, single, true, false)],
    )
    .await;
    let mut ids = Vec::new();
    for _ in 0..if single { 1 } else { 2 } {
        ids.push(
            sources
                .create(create("recover", Some("旧主体".as_bytes()), None))
                .await
                .unwrap()
                .id,
        );
    }
    let plugins = {
        let mut state = mock.state.lock().unwrap();
        state.handles.clear();
        std::mem::take(&mut state.plugins)
    };
    // 模拟旧实现误发 Removed 后的内存漂移，数据库中的已配实例仍然存在。
    sources.plugin_removed("recover");
    assert!(sources.0.records.read().unwrap().is_empty());
    assert_eq!(
        state
            .db
            .source_instances_for_plugin("recover")
            .await
            .unwrap()
            .len(),
        ids.len()
    );
    mock.state.lock().unwrap().plugins = plugins;
    mock.restart("recover");
    sources.reload_plugin("recover").await.unwrap();
    assert_eq!(sources.0.records.read().unwrap().len(), ids.len());
    assert_eq!(sources.0.loaded.read().unwrap().len(), ids.len());
    let list = sources.list().unwrap().remove(0);
    assert_eq!(list.instances.len(), ids.len());
    assert!(
        list.instances
            .iter()
            .all(|view| view.state == "ready" && ids.contains(&view.id))
    );
    let candidates = sources.candidates("wy", SourceAction::MusicUrl, SourceRole::Normal);
    assert_eq!(candidates.len(), ids.len());
    mock.plan(
        "recover",
        "sample",
        Quality::K320,
        Plan::url("https://media.invalid/sample.mp3", Duration::ZERO),
    );
    for candidate in candidates {
        assert!(ids.contains(&candidate.id));
        sources
            .music_url(&candidate, &track("wy", "sample"), Quality::K320)
            .await
            .unwrap();
        assert_eq!(
            sources.record(&candidate.id).unwrap().payload.as_deref(),
            Some("旧主体".as_bytes())
        );
    }
    assert_eq!(
        state
            .db
            .source_instances_for_plugin("recover")
            .await
            .unwrap()
            .len(),
        ids.len()
    );
    sources.shutdown().await;
}

#[tokio::test]
async fn ready从数据库恢复single已配实例而不是撞唯一约束重建草稿() {
    recover_persisted_instances(true).await;
}

#[tokio::test]
async fn ready从数据库恢复multiple全部实例装载句柄与播放候选() {
    recover_persisted_instances(false).await;
}

#[test]
fn 来源url出站错误统一映射且日志不回显地址或原始原因() {
    use http::StatusCode;
    const RAW_REASON: &str = "https://credential-user:credential-password@example.test/private-path?token=private-query raw-network-secret";
    let url = reqwest::Url::parse(
        "https://credential-user:credential-password@example.test/private-path?token=private-query",
    )
    .unwrap();
    let mut cases = vec![
        (
            NetworkError::PrivateAddress,
            ErrorCode::BadRequest,
            "来源 URL 解析到了内网或保留地址；如在代理 Fake-IP 环境下使用，请在系统设置中开启“允许私网目标”",
            StatusCode::BAD_REQUEST,
            "private_address",
        ),
        (
            NetworkError::InvalidRequest(RAW_REASON),
            ErrorCode::BadRequest,
            "来源 URL 或请求参数不合法",
            StatusCode::BAD_REQUEST,
            "invalid_request",
        ),
        (
            NetworkError::BodyTooLarge(4096),
            ErrorCode::LimitExceeded,
            "来源主体超过插件允许的大小上限",
            StatusCode::UNPROCESSABLE_ENTITY,
            "body_too_large",
        ),
        (
            NetworkError::Dns(std::io::Error::other(RAW_REASON)),
            ErrorCode::Upstream,
            "来源 URL 域名解析失败",
            StatusCode::BAD_GATEWAY,
            "dns",
        ),
        (
            NetworkError::NoAddress,
            ErrorCode::Upstream,
            "来源 URL 域名解析失败",
            StatusCode::BAD_GATEWAY,
            "dns",
        ),
        (
            NetworkError::Proxy(RAW_REASON),
            ErrorCode::Upstream,
            "通过代理下载来源 URL 失败",
            StatusCode::BAD_GATEWAY,
            "proxy",
        ),
        (
            NetworkError::Redirect(RAW_REASON),
            ErrorCode::Upstream,
            "来源 URL 重定向失败或超过跳转限制",
            StatusCode::BAD_GATEWAY,
            "redirect",
        ),
        (
            NetworkError::Transport(std::io::Error::other(RAW_REASON)),
            ErrorCode::Upstream,
            "来源 URL 下载失败",
            StatusCode::BAD_GATEWAY,
            "network",
        ),
        (
            NetworkError::InvalidConfig(RAW_REASON),
            ErrorCode::Upstream,
            "来源 URL 下载失败",
            StatusCode::BAD_GATEWAY,
            "network",
        ),
    ];
    for phase in [
        TimeoutPhase::Connect,
        TimeoutPhase::ResponseHeaders,
        TimeoutPhase::ReadIdle,
        TimeoutPhase::Total,
    ] {
        cases.push((
            NetworkError::Timeout(phase),
            ErrorCode::Timeout,
            "来源 URL 下载超时",
            StatusCode::GATEWAY_TIMEOUT,
            "timeout",
        ));
    }
    for (network_error, code, message, status, kind) in cases {
        let logs = DownloadLogs::default();
        let error = tracing::dispatcher::with_default(&logs.dispatch(), || {
            updates::download_error(network_error.into(), &url)
        });
        assert_eq!(error.0.code, code);
        assert_eq!(error.0.message, message);
        assert_eq!(
            crate::web::WebError::from(error).into_response().status(),
            status
        );
        let logs = logs.text();
        assert!(logs.contains("WARN"));
        assert!(logs.contains("host=\"example.test\""));
        assert!(logs.contains(&format!("kind=\"{kind}\"")));
        for sensitive in [
            url.as_str(),
            "credential-user",
            "credential-password",
            "private-path",
            "private-query",
            "raw-network-secret",
        ] {
            assert!(!logs.contains(sensitive), "告警不得回显地址或原始错误");
        }
    }
}

#[tokio::test]
async fn 来源url私网与fake_ip拦截明确提示设置且日志不泄露查询参数() {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    assert!(!state.settings.snapshot().network_allow_private);
    let (sources, _) = service(
        &state,
        vec![manifest("normal", SourceRole::Normal, false, true, false)],
    )
    .await;
    let plugin = sources.plugin("normal").unwrap();
    let spec = &plugin.manifest.source.as_ref().unwrap().instance;
    for host in ["127.0.0.1", "198.18.0.29"] {
        let url = format!("http://{host}:1/private-path?token=private-query");
        let logs = DownloadLogs::default();
        let error = sources
            .download_payload(&url, spec)
            .with_subscriber(logs.dispatch())
            .await
            .unwrap_err();
        assert_eq!(error.0.code, ErrorCode::BadRequest);
        assert!(error.0.message.contains("内网或保留地址"));
        assert!(error.0.message.contains("Fake-IP"));
        assert!(error.0.message.contains("允许私网目标"));
        assert_eq!(
            crate::web::WebError::from(error).into_response().status(),
            http::StatusCode::BAD_REQUEST
        );
        let logs = logs.text();
        assert!(logs.contains(&format!("host=\"{host}\"")));
        assert!(logs.contains("kind=\"private_address\""));
        for sensitive in [url.as_str(), "private-path", "private-query", "token="] {
            assert!(!logs.contains(sensitive));
        }
    }
    sources.shutdown().await;
}

#[tokio::test]
async fn 来源url已知长度与分块主体超限均返回422且不泄露正文() {
    use crate::media::probe::tests::{HttpAudio, private_network};
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    private_network(&state.settings).await;
    let (sources, _) = service(
        &state,
        vec![manifest("normal", SourceRole::Normal, false, true, false)],
    )
    .await;
    let plugin = sources.plugin("normal").unwrap();
    let spec = &plugin.manifest.source.as_ref().unwrap().instance;
    let sized = HttpAudio::start(
        b"private-body-secret".repeat(300),
        http::StatusCode::OK,
        http::HeaderMap::new(),
    )
    .await;
    // 无 Content-Length 的分块响应，确保超限在 collect 阶段才被发现。
    let router = axum::Router::new().route(
        "/private-path",
        axum::routing::get(|| async {
            axum::body::Body::from_stream(futures_util::stream::iter([
                Ok::<_, std::io::Error>(vec![b'a'; 4096]),
                Ok(b"private-body-secret".to_vec()),
            ]))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let streamed = format!(
        "http://{}/private-path?token=private-query",
        listener.local_addr().unwrap()
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    for url in [format!("{}?token=private-query", sized.url), streamed] {
        let logs = DownloadLogs::default();
        let error = sources
            .download_payload(&url, spec)
            .with_subscriber(logs.dispatch())
            .await
            .unwrap_err();
        assert_eq!(error.0.code, ErrorCode::LimitExceeded);
        assert_eq!(error.0.message, "来源主体超过插件允许的大小上限");
        assert_eq!(
            crate::web::WebError::from(error).into_response().status(),
            http::StatusCode::UNPROCESSABLE_ENTITY
        );
        let logs = logs.text();
        assert!(logs.contains("host=\"127.0.0.1\""));
        assert!(logs.contains("kind=\"body_too_large\""));
        for sensitive in [
            url.as_str(),
            "private-path",
            "private-query",
            "private-body-secret",
            "/audio",
        ] {
            assert!(!logs.contains(sensitive));
        }
    }
    server.abort();
    let _ = server.await;
    sources.shutdown().await;
}

#[tokio::test]
async fn 来源url正常下载及空主体和失败状态保持安全契约() {
    use crate::media::probe::tests::{HttpAudio, private_network};
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    private_network(&state.settings).await;
    let (sources, _) = service(
        &state,
        vec![manifest("normal", SourceRole::Normal, false, true, false)],
    )
    .await;
    let plugin = sources.plugin("normal").unwrap();
    let spec = &plugin.manifest.source.as_ref().unwrap().instance;
    let upstream = HttpAudio::start(
        b"payload".to_vec(),
        http::StatusCode::OK,
        http::HeaderMap::new(),
    )
    .await;
    let logs = DownloadLogs::default();
    let bytes = sources
        .download_payload(&format!("{}?token=private-query", upstream.url), spec)
        .with_subscriber(logs.dispatch())
        .await
        .unwrap();
    assert_eq!(bytes, b"payload");
    assert!(logs.text().is_empty());
    for (status, body, code, message, kind) in [
        (
            http::StatusCode::BAD_GATEWAY,
            b"private-body-secret".to_vec(),
            ErrorCode::Upstream,
            "来源 URL 返回了失败状态",
            "http_status",
        ),
        (
            http::StatusCode::OK,
            Vec::new(),
            ErrorCode::BadRequest,
            "来源主体为空",
            "empty_body",
        ),
    ] {
        let upstream = HttpAudio::start(body, status, http::HeaderMap::new()).await;
        let url = format!("{}?token=private-query", upstream.url);
        let logs = DownloadLogs::default();
        let error = sources
            .download_payload(&url, spec)
            .with_subscriber(logs.dispatch())
            .await
            .unwrap_err();
        assert_eq!(error.0.code, code);
        assert_eq!(error.0.message, message);
        let logs = logs.text();
        assert!(logs.contains("host=\"127.0.0.1\""));
        assert!(logs.contains(&format!("kind=\"{kind}\"")));
        if !status.is_success() {
            assert!(logs.contains(&format!("status={}", status.as_u16())));
        }
        for sensitive in [
            url.as_str(),
            "private-query",
            "private-body-secret",
            "/audio",
        ] {
            assert!(!logs.contains(sensitive));
        }
    }
    sources.shutdown().await;
}

#[tokio::test]
async fn 来源url解析失败返回安全参数错误且告警不回显原始输入() {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    let (sources, _) = service(
        &state,
        vec![manifest("normal", SourceRole::Normal, false, true, false)],
    )
    .await;
    let plugin = sources.plugin("normal").unwrap();
    let spec = &plugin.manifest.source.as_ref().unwrap().instance;
    let logs = DownloadLogs::default();
    let error = sources
        .download_payload("http://[invalid/private-path?token=private-query", spec)
        .with_subscriber(logs.dispatch())
        .await
        .unwrap_err();
    assert_eq!(error.0.code, ErrorCode::BadRequest);
    assert_eq!(error.0.message, "来源 URL 无效");
    let logs = logs.text();
    assert!(logs.contains("kind=\"invalid_request\""));
    assert!(!logs.contains("private-path"));
    assert!(!logs.contains("private-query"));
    sources.shutdown().await;
}

#[tokio::test]
async fn 唯一空白草稿patch_url一次完成下载装载并就绪() {
    use crate::media::probe::tests::{HttpAudio, private_network};
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    private_network(&state.settings).await;
    let (sources, mock) = service(
        &state,
        vec![manifest("single", SourceRole::Normal, true, true, false)],
    )
    .await;
    sources.ensure_ready().await;
    let draft = sources.list().unwrap().remove(0).instances.remove(0);
    assert_eq!(draft.state, "unconfigured");
    assert!(draft.payload_bytes.is_none());
    let upstream = HttpAudio::start(
        b"first-payload".to_vec(),
        http::StatusCode::OK,
        http::HeaderMap::new(),
    )
    .await;
    let saved = sources
        .update(
            &draft.id,
            InstancePatch {
                url: Some(upstream.url.clone()),
                auto_update: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(saved.id, draft.id);
    assert_eq!(saved.state, "ready");
    assert_eq!(saved.payload_bytes, Some(b"first-payload".len()));
    assert_eq!(saved.update_result.as_deref(), Some("updated"));
    assert!(saved.last_checked_at.is_some());
    assert_eq!(saved.url.as_deref(), Some(upstream.url.as_str()));
    assert!(saved.auto_update);
    let record = state.db.source_instance(&draft.id).await.unwrap().unwrap();
    assert_eq!(record.payload.as_deref(), Some(b"first-payload".as_slice()));
    assert_eq!(record.state, "ready");
    assert_eq!(record.update_attempts, 1);
    assert_eq!(mock.state.lock().unwrap().loads.len(), 1);
    let handle = mock.handle("single");
    assert_eq!(
        mock.state.lock().unwrap().handles[&("single".into(), handle)].payload_b64,
        Some(STANDARD.encode(b"first-payload"))
    );
    assert_eq!(
        sources.candidates("wy", SourceAction::MusicUrl, SourceRole::Normal)[0].id,
        draft.id
    );
    sources.shutdown().await;
}

#[tokio::test]
async fn patch拒绝同时提交主体与非空url但允许上传同时清除来源() {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    let (sources, mock) = service(
        &state,
        vec![manifest("single", SourceRole::Normal, true, true, false)],
    )
    .await;
    sources.ensure_ready().await;
    let draft = sources.list().unwrap().remove(0).instances.remove(0);
    let error = sources
        .update(
            &draft.id,
            InstancePatch {
                payload_b64: Some(STANDARD.encode(b"upload")),
                url: Some("http://127.0.0.1:1/不得下载".into()),
                ..Default::default()
            },
        )
        .await
        .err()
        .unwrap();
    assert_eq!(error.0.code, ErrorCode::BadRequest);
    let record = state.db.source_instance(&draft.id).await.unwrap().unwrap();
    assert!(record.payload.is_none() && record.url.is_none());
    assert!(mock.state.lock().unwrap().loads.is_empty());
    let saved = sources
        .update(
            &draft.id,
            InstancePatch {
                payload_b64: Some(STANDARD.encode(b"upload")),
                url: Some("  ".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(saved.state, "ready");
    assert!(saved.url.is_none());
    sources.shutdown().await;
}

#[tokio::test]
async fn 空白草稿url首配装载失败保留旧草稿与数据库内容() {
    use crate::media::probe::tests::{HttpAudio, private_network};
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    private_network(&state.settings).await;
    let (sources, mock) = service(
        &state,
        vec![manifest("single", SourceRole::Normal, true, true, false)],
    )
    .await;
    sources.ensure_ready().await;
    let draft = sources.list().unwrap().remove(0).instances.remove(0);
    let upstream = HttpAudio::start(
        b"bad".to_vec(),
        http::StatusCode::OK,
        http::HeaderMap::new(),
    )
    .await;
    mock.state.lock().unwrap().reject = Some(STANDARD.encode(b"bad"));
    let error = sources
        .update(
            &draft.id,
            InstancePatch {
                url: Some(upstream.url.clone()),
                ..Default::default()
            },
        )
        .await
        .err()
        .unwrap();
    assert_eq!(error.0.code, ErrorCode::LoadFailed);
    let record = state.db.source_instance(&draft.id).await.unwrap().unwrap();
    assert_eq!(record.state, "unconfigured");
    assert!(record.payload.is_none() && record.url.is_none());
    assert!(sources.0.loaded.read().unwrap().is_empty());
    sources.shutdown().await;
}

#[tokio::test]
async fn url导入更新保留旧主体且失败重试预算跨恢复保留() {
    use crate::media::probe::tests::{HttpAudio, private_network};
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    private_network(&state.settings).await;
    let (sources, mock) = service(
        &state,
        vec![manifest("normal", SourceRole::Normal, false, true, false)],
    )
    .await;
    let first =
        HttpAudio::start(b"v1".to_vec(), http::StatusCode::OK, http::HeaderMap::new()).await;
    let mut input = create("normal", None, None);
    input.url = Some(first.url.clone());
    input.auto_update = true;
    let instance = sources.create(input).await.unwrap();
    assert!(instance.last_checked_at.is_some());
    assert!(!updates::due(
        &sources.record(&instance.id).unwrap(),
        now_ms()
    ));
    let old_handle = mock.handle("normal");
    assert_eq!(
        sources
            .check_update(&instance.id)
            .await
            .unwrap()
            .update_result
            .as_deref(),
        Some("unchanged")
    );
    assert_eq!(mock.handle("normal"), old_handle);
    let second =
        HttpAudio::start(b"v2".to_vec(), http::StatusCode::OK, http::HeaderMap::new()).await;
    sources
        .update(
            &instance.id,
            InstancePatch {
                url: Some(second.url.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let updated = sources.check_update(&instance.id).await.unwrap();
    assert_eq!(updated.update_result.as_deref(), Some("updated"));
    assert_ne!(mock.handle("normal"), old_handle);
    let good_handle = mock.handle("normal");
    let bad = HttpAudio::start(
        b"bad".to_vec(),
        http::StatusCode::OK,
        http::HeaderMap::new(),
    )
    .await;
    mock.state.lock().unwrap().reject = Some(STANDARD.encode(b"bad"));
    sources
        .update(
            &instance.id,
            InstancePatch {
                url: Some(bad.url.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let failed = sources.check_update(&instance.id).await.unwrap();
    assert_eq!(failed.update_result.as_deref(), Some("failed"));
    assert_eq!(
        sources.record(&instance.id).unwrap().payload.as_deref(),
        Some(b"v2".as_slice())
    );
    assert_eq!(mock.handle("normal"), good_handle);
    assert!(failed.retry_at.unwrap() >= failed.last_checked_at.unwrap() + 300_000);
    for attempt in 2..=3 {
        let mut record = sources.record(&instance.id).unwrap();
        let expected = record.updated_at;
        record.retry_at = Some(now_ms() - 1);
        record.updated_at += 1;
        sources
            .save_record(record, Some(expected), false)
            .await
            .unwrap();
        sources.run_updates();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let record = sources.record(&instance.id).unwrap();
                if record.update_attempts == attempt
                    && record.update_result.as_deref() == Some("failed")
                    && !sources.0.checks.lock().unwrap().contains(&instance.id)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(mock.handle("normal"), good_handle);
    }
    let final_record = sources.record(&instance.id).unwrap();
    assert_eq!(final_record.update_attempts, 3);
    assert!(final_record.retry_at.is_none());
    assert!(!updates::due(&final_record, now_ms()));
    sources.shutdown().await;
    let restored = Sources::assemble(
        state.db.clone(),
        state.secret_box.clone(),
        mock.clone(),
        state.outbound.clone(),
        None,
    )
    .await
    .unwrap();
    restored.ensure_ready().await;
    assert_eq!(restored.record(&instance.id).unwrap().update_attempts, 3);
    assert!(!updates::due(
        &restored.record(&instance.id).unwrap(),
        now_ms()
    ));
    restored.shutdown().await;
}

#[tokio::test]
async fn 更新下载前持久预占且取消等待或并发编辑不覆盖新配置() {
    use crate::media::probe::tests::{HttpAudio, private_network};
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    private_network(&state.settings).await;
    let (sources, _) = service(
        &state,
        vec![manifest("normal", SourceRole::Normal, false, true, false)],
    )
    .await;
    let old = HttpAudio::start(
        b"old".to_vec(),
        http::StatusCode::OK,
        http::HeaderMap::new(),
    )
    .await;
    let mut input = create("normal", None, None);
    input.url = Some(old.url.clone());
    input.auto_update = true;
    let instance = sources.create(input).await.unwrap();
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let start = entered.clone();
    let resume = release.clone();
    let router = axum::Router::new().route(
        "/update",
        axum::routing::get(move || {
            let start = start.clone();
            let resume = resume.clone();
            async move {
                start.notify_one();
                resume.notified().await;
                "new"
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/update", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    sources
        .update(
            &instance.id,
            InstancePatch {
                url: Some(url),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let worker = sources.clone();
    let id = instance.id.clone();
    let waiting = tokio::spawn(async move { worker.check_update(&id).await });
    entered.notified().await;
    let reserved = state
        .db
        .source_instance(&instance.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reserved.update_result.as_deref(), Some("checking"));
    assert_eq!(reserved.update_attempts, 1);
    assert!(!updates::due(&reserved, now_ms()));
    assert!(updates::due(&reserved, reserved.retry_at.unwrap()));
    waiting.abort();
    let _ = waiting.await;
    let edited = sources
        .update(
            &instance.id,
            InstancePatch {
                name: Some("并发新名称".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(edited.update_result.as_deref(), Some("cancelled"));
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(3), async {
        while sources.0.checks.lock().unwrap().contains(&instance.id) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let record = sources.record(&instance.id).unwrap();
    assert_eq!(record.name, "并发新名称");
    assert_eq!(record.payload.as_deref(), Some(b"old".as_slice()));
    assert_eq!(record.updated_at, edited.updated_at);
    server.abort();
    let _ = server.await;
    sources.shutdown().await;
}

#[tokio::test]
async fn 通信静默与插件上游错误区分且降档统计保留原请求档() {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    let (sources, mock) = service(
        &state,
        vec![manifest("normal", SourceRole::Normal, false, false, false)],
    )
    .await;
    let instance = sources.create(create("normal", None, None)).await.unwrap();
    let candidate = sources
        .candidates("wy", SourceAction::MusicUrl, SourceRole::Normal)
        .remove(0);
    let track = track("wy", "a");
    mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::url("https://media.invalid/a", Duration::ZERO),
    );
    sources
        .music_url_for(&candidate, &track, Quality::K320, Quality::Flac)
        .await
        .unwrap();
    let stats = sources.call_statistics(&instance.id, 1).unwrap();
    assert_eq!(stats.recent[0].requested_quality, Some(Quality::Flac));
    assert_eq!(stats.total.downgrades, 1);
    for _ in 0..2 {
        let response: Result<(), SourceError> = Err(SourceError::call(CallError::Remote {
            status: http::StatusCode::BAD_GATEWAY,
            error: PluginError::new(ErrorCode::Upstream, "不能导出的原文"),
        }));
        sources.record_action(&candidate, "wy", "lyric", &response, false, Duration::ZERO);
    }
    assert!(sources.can_call(&candidate, "wy"));
    sources.reset_schedule(&instance.id).await.unwrap();
    let response: Result<(), SourceError> = Err(SourceError::call(CallError::Timeout));
    assert!(!response.as_ref().unwrap_err().1);
    sources.record_action(&candidate, "wy", "lyric", &response, false, Duration::ZERO);
    // 同批次静默只计一次；第二次使用跨出固定五秒合并窗口的调度时刻。
    sources.0.scheduler.lock().unwrap().heard(
        &candidate.id,
        "wy",
        "lyric",
        &candidate.fingerprint,
        false,
        now_ms() + 5001,
    );
    assert!(sources.can_call(&candidate, "wy"));
    assert!(sources.begin_call(&candidate, "wy", "lyric").is_err());
    sources.shutdown().await;
}

#[test]
fn 插件细分原因只保留协议白名单() {
    for (reason, kept) in [
        (Some("private_address"), Some("private_address")),
        (Some("service_unavailable"), Some("service_unavailable")),
        (Some("quota_exhausted"), Some("quota_exhausted")),
        (Some("Private_Address"), None),
        (
            Some("private-fixture-key https://audio.invalid/?apikey=x"),
            None,
        ),
        (Some(""), None),
        (None, None),
    ] {
        let mut error = PluginError::new(ErrorCode::Upstream, "不能导出的原文");
        error.reason = reason.map(str::to_owned);
        let error = SourceError::call(CallError::Remote {
            status: http::StatusCode::BAD_GATEWAY,
            error,
        });
        assert_eq!(error.0.code, ErrorCode::Upstream);
        assert_eq!(error.0.message, "音源未能返回有效结果");
        assert_eq!(error.0.reason.as_deref(), kept);
    }
}

#[tokio::test]
async fn 停用时坏内容仍需验证且无关慢装载不阻塞就绪音源() {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    let (sources, mock) = service(
        &state,
        vec![
            manifest("fast", SourceRole::Normal, false, true, false),
            manifest("slow", SourceRole::Normal, false, true, false),
        ],
    )
    .await;
    let instance = sources
        .create(create("fast", Some(b"good"), None))
        .await
        .unwrap();
    sources
        .create(create("slow", Some(b"good"), None))
        .await
        .unwrap();
    let old = mock.handle("fast");
    mock.state.lock().unwrap().reject = Some(STANDARD.encode(b"bad"));
    assert_eq!(
        sources
            .update(
                &instance.id,
                InstancePatch {
                    enabled: Some(false),
                    payload_b64: Some(STANDARD.encode(b"bad")),
                    ..Default::default()
                }
            )
            .await
            .err()
            .unwrap()
            .0
            .code,
        ErrorCode::LoadFailed
    );
    assert!(sources.record(&instance.id).unwrap().enabled);
    assert_eq!(mock.handle("fast"), old);
    mock.restart("fast");
    mock.restart("slow");
    mock.state
        .lock()
        .unwrap()
        .load_delays
        .insert("slow".into(), Duration::from_millis(600));
    let started = Instant::now();
    sources.ensure_platform("wy").await;
    assert!(started.elapsed() < Duration::from_millis(400));
    assert_ne!(mock.handle("fast"), old);
    sources.shutdown().await;
}

#[test]
fn 纯密钥匹配不包含空默认值且支持_百分号与表单编码() {
    let spec = manifest("normal", SourceRole::Normal, false, false, false)
        .source
        .unwrap()
        .instance
        .fields;
    assert!(!url_contains_secret(
        "https://media.invalid/a",
        &json!({"apiKey":""}).as_object().unwrap().clone(),
        &spec
    ));
    for url in [
        "https://media.invalid/key-abc",
        "https://media.invalid/key%2Dabc",
    ] {
        assert!(url_contains_secret(
            url,
            &json!({"apiKey":"key-abc"}).as_object().unwrap().clone(),
            &spec
        ));
    }
}

#[tokio::test]
async fn 调度角色与层级只改设置不重装不变指纹且保留评分() {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    let (sources, mock) = service(
        &state,
        vec![
            manifest("normal", SourceRole::Normal, false, true, false),
            manifest("backup", SourceRole::Fallback, false, false, false),
        ],
    )
    .await;
    let ids = |sources: &Sources, role| {
        sources
            .candidates("wy", SourceAction::MusicUrl, role)
            .into_iter()
            .map(|candidate| candidate.id)
            .collect::<Vec<_>>()
    };
    let patch = |value: serde_json::Value| serde_json::from_value::<InstancePatch>(value).unwrap();
    let first = sources
        .create(create("normal", Some(b"a"), None))
        .await
        .unwrap();
    let second = sources
        .create(create("normal", Some(b"b"), None))
        .await
        .unwrap();
    let backup = sources.create(create("backup", None, None)).await.unwrap();
    assert_eq!((first.role, first.tier), (SourceRole::Normal, 1));
    assert_eq!((backup.role, backup.tier), (SourceRole::Fallback, 1));
    let candidate = sources
        .candidates("wy", SourceAction::MusicUrl, SourceRole::Normal)
        .into_iter()
        .find(|candidate| candidate.id == first.id)
        .unwrap();
    sources.report_media(&candidate, "wy", false, -1);
    sources.flush_schedules().await;
    assert_eq!(state.db.source_schedules().await.unwrap().len(), 1);

    // 只改层级：不重装、不改内容指纹，评分及其持久化保留，但播放缓存身份变化。
    let loads = mock.state.lock().unwrap().loads.len();
    let key = sources.cache_key();
    let moved = sources
        .update(&first.id, patch(json!({"tier":2})))
        .await
        .unwrap();
    assert_eq!(moved.tier, 2);
    assert_eq!(moved.fingerprint, first.fingerprint);
    assert!(moved.updated_at > first.updated_at);
    assert_eq!(mock.state.lock().unwrap().loads.len(), loads);
    assert_ne!(sources.cache_key(), key);
    assert!(!sources.schedule(&first.id).unwrap().is_empty());
    sources.flush_schedules().await;
    assert_eq!(state.db.source_schedules().await.unwrap().len(), 1);
    let stored = state.db.source_instance(&first.id).await.unwrap().unwrap();
    assert_eq!((stored.role, stored.tier), (None, 2));
    assert_eq!(
        ids(&sources, SourceRole::Normal),
        vec![second.id.clone(), first.id.clone()]
    );

    // 兜底提为主力后与普通音源同层排序并开始评分；选回清单角色即恢复跟随。
    let promoted = sources
        .update(&backup.id, patch(json!({"role":"normal","tier":1})))
        .await
        .unwrap();
    assert_eq!((promoted.role, promoted.tier), (SourceRole::Normal, 1));
    assert_eq!(
        state
            .db
            .source_instance(&backup.id)
            .await
            .unwrap()
            .unwrap()
            .role,
        Some(SourceRole::Normal)
    );
    assert!(ids(&sources, SourceRole::Fallback).is_empty());
    // 同层内的先后取决于评分与创建时间，这里只断言层级分组。
    let mut normal = ids(&sources, SourceRole::Normal);
    assert_eq!(normal.pop(), Some(first.id.clone()));
    normal.sort();
    let mut expected = vec![second.id.clone(), backup.id.clone()];
    expected.sort();
    assert_eq!(normal, expected);
    let candidate = sources
        .candidates("wy", SourceAction::MusicUrl, SourceRole::Normal)
        .into_iter()
        .find(|candidate| candidate.id == backup.id)
        .unwrap();
    assert_eq!(candidate.role, SourceRole::Normal);
    sources.report_media(&candidate, "wy", true, 10);
    assert!(!sources.schedule(&backup.id).unwrap().is_empty());
    let restored = sources
        .update(&backup.id, patch(json!({"role":"fallback"})))
        .await
        .unwrap();
    assert_eq!(restored.role, SourceRole::Fallback);
    assert_eq!(sources.record(&backup.id).unwrap().role, None);

    // 普通音源降为兜底：不评分、不暂停，兜底候选按层级再按创建顺序。
    let demoted = sources
        .update(&second.id, patch(json!({"role":"fallback","tier":3})))
        .await
        .unwrap();
    assert_eq!((demoted.role, demoted.tier), (SourceRole::Fallback, 3));
    assert_eq!(
        sources.record(&second.id).unwrap().role,
        Some(SourceRole::Fallback)
    );
    assert_eq!(ids(&sources, SourceRole::Normal), vec![first.id.clone()]);
    assert_eq!(
        ids(&sources, SourceRole::Fallback),
        vec![backup.id.clone(), second.id.clone()]
    );
    sources
        .update(&backup.id, patch(json!({"tier":4})))
        .await
        .unwrap();
    assert_eq!(
        ids(&sources, SourceRole::Fallback),
        vec![second.id.clone(), backup.id.clone()]
    );

    // 非法层级拒绝且不改原值；非法角色和非整数层级在 JSON 解析阶段拒绝。
    for tier in [0, 10, -1, 300] {
        let error = sources
            .update(&first.id, patch(json!({"tier":tier})))
            .await
            .err()
            .unwrap();
        assert_eq!(error.0.code, ErrorCode::BadRequest);
    }
    assert_eq!(sources.record(&first.id).unwrap().tier, 2);
    assert!(serde_json::from_value::<InstancePatch>(json!({"role":"primary"})).is_err());
    assert!(serde_json::from_value::<InstancePatch>(json!({"tier":1.5})).is_err());
    assert!(
        serde_json::from_value::<CreateInstance>(json!({"pluginId":"normal","role":"x"})).is_err()
    );

    // 新建可直接携带调度设置；与清单一致的角色存为跟随。
    let created = sources
        .create(
            serde_json::from_value(json!({
                "pluginId":"normal","payloadB64":STANDARD.encode(b"c"),"role":"fallback","tier":4
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!((created.role, created.tier), (SourceRole::Fallback, 4));
    let same = sources
        .create(serde_json::from_value(json!({"pluginId":"backup","role":"fallback"})).unwrap())
        .await
        .unwrap();
    assert_eq!(same.role, SourceRole::Fallback);
    assert_eq!(sources.record(&same.id).unwrap().role, None);
    assert_eq!(
        sources
            .create(
                serde_json::from_value(json!({
                    "pluginId":"normal","payloadB64":STANDARD.encode(b"d"),"tier":10
                }))
                .unwrap(),
            )
            .await
            .err()
            .unwrap()
            .0
            .code,
        ErrorCode::BadRequest
    );

    // 尚未装载的实例只改调度设置也不触发装载（否则这里会因坏主体返回装载失败）。
    mock.state.lock().unwrap().plugins[0].enabled = false;
    let waiting = sources
        .create(create("normal", Some(b"e"), None))
        .await
        .unwrap();
    assert_eq!(waiting.state, "waiting_plugin");
    mock.state.lock().unwrap().plugins[0].enabled = true;
    mock.state.lock().unwrap().reject = Some(STANDARD.encode(b"e"));
    let loads = mock.state.lock().unwrap().loads.len();
    let view = sources
        .update(&waiting.id, patch(json!({"tier":5,"role":"fallback"})))
        .await
        .unwrap();
    assert_eq!(
        (view.state.as_str(), view.tier, view.role),
        ("waiting_plugin", 5, SourceRole::Fallback)
    );
    assert_eq!(view.fingerprint, waiting.fingerprint);
    assert_eq!(mock.state.lock().unwrap().loads.len(), loads);
    sources.shutdown().await;
}

pub(crate) fn restore_schedule(sources: &Sources, candidate: &Candidate, keys: serde_json::Value) {
    let raw = json!({"version":1,"fingerprint":candidate.fingerprint,"keys":keys}).to_string();
    let mut scheduler = sources.0.scheduler.lock().unwrap();
    assert!(scheduler.restore(&candidate.id, &raw, now_ms()));
    scheduler.retry_persist(candidate.id.clone());
}

/// 使用真实持久化格式模拟重启，不根据 retry_until 重建暂停原因。
pub(crate) fn roundtrip_schedule(sources: &Sources, id: &str) {
    let now = now_ms();
    let mut scheduler = sources.0.scheduler.lock().unwrap();
    scheduler.retry_persist(id.into());
    let raw = scheduler
        .drain_dirty(now)
        .into_iter()
        .find(|entry| entry.0 == id)
        .unwrap()
        .2
        .unwrap();
    scheduler.reset(id);
    assert!(scheduler.restore(id, &raw, now));
    scheduler.retry_persist(id.into());
}

/// 回退固定失败批次起点，不等待真实五秒，也不改变样本年龄或隔离期限。
pub(crate) fn separate_failure_batch(sources: &Sources, id: &str) {
    let now = now_ms();
    let mut scheduler = sources.0.scheduler.lock().unwrap();
    scheduler.retry_persist(id.into());
    let raw = scheduler
        .drain_dirty(now)
        .into_iter()
        .find(|entry| entry.0 == id)
        .unwrap()
        .2
        .unwrap();
    let mut raw: serde_json::Value = serde_json::from_str(&raw).unwrap();
    for key in raw["keys"].as_array_mut().unwrap() {
        if key["consecutive"].as_u64().unwrap() > 0 {
            key["lastFail"] = json!(now - schedule::FAIL_GRACE - 1);
        }
    }
    assert!(scheduler.restore(id, &raw.to_string(), now));
    scheduler.retry_persist(id.into());
}

#[tokio::test]
async fn 取链成功只记调用统计不刷分不清静默且闭环统一music_url() {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    let (sources, mock) = service(
        &state,
        vec![manifest("normal", SourceRole::Normal, false, false, false)],
    )
    .await;
    sources.create(create("normal", None, None)).await.unwrap();
    let candidate = sources
        .candidates("wy", SourceAction::MusicUrl, SourceRole::Normal)
        .remove(0);
    let now = now_ms();
    restore_schedule(
        &sources,
        &candidate,
        json!([{
            "platform":"wy","action":"musicUrl","samples":[{"at":now,"weight":-1.0,"ms":-1}],
            "consecutive":1,"lastFail":now,"cooldown":0,"retryUntil":0,"silent":1,"lastSilent":now
        }]),
    );
    mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::url("https://media.invalid/a", Duration::from_millis(5)),
    );
    sources
        .music_url_for(&candidate, &track("wy", "a"), Quality::K320, Quality::Flac)
        .await
        .unwrap();
    let status = sources.schedule(&candidate.id).unwrap().remove(0);
    assert_eq!(
        (status.success, status.failed, status.consecutive_failures),
        (0, 1, 1)
    );
    assert!(status.score < 0.0);
    let stats = sources.call_statistics(&candidate.id, 1).unwrap();
    assert_eq!(
        (
            stats.total.calls,
            stats.total.success,
            stats.total.downgrades
        ),
        (1, 1, 1)
    );
    // 第二批静默仍会熔断，证明 URL 字符串没有清零静默计数。
    sources.0.scheduler.lock().unwrap().heard(
        &candidate.id,
        "wy",
        "musicUrl",
        &candidate.fingerprint,
        false,
        now + schedule::FAIL_GRACE,
    );
    assert!(!sources.can_call(&candidate, "wy"));
    sources.report_media(&candidate, "wy", false, -1);
    assert_eq!(sources.schedule(&candidate.id).unwrap()[0].failed, 2);
    sources.report_playback(&candidate, "wy", true, true, 400);
    let status = sources.schedule(&candidate.id).unwrap().remove(0);
    assert_eq!(status.action, "musicUrl");
    assert_eq!(
        (
            status.success,
            status.failed,
            status.consecutive_failures,
            status.retry_until
        ),
        (1, 2, 0, 0)
    );
    sources.shutdown().await;
}

#[tokio::test]
async fn 旧media键不参与排序且限流按平台隔离并保留retry_after() {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    let (sources, mock) = service(
        &state,
        vec![
            manifest("bad", SourceRole::Normal, false, false, false),
            manifest("good", SourceRole::Normal, false, false, false),
        ],
    )
    .await;
    for id in ["bad", "good"] {
        sources.create(create(id, None, None)).await.unwrap();
    }
    let candidates = sources.candidates("wy", SourceAction::MusicUrl, SourceRole::Normal);
    let bad = candidates.iter().find(|c| c.plugin_id == "bad").unwrap();
    let good = candidates.iter().find(|c| c.plugin_id == "good").unwrap();
    let now = now_ms();
    restore_schedule(
        &sources,
        bad,
        json!([
            {"platform":"wy","action":"musicUrl","samples":[{"at":now,"weight":-1.0,"ms":-1}],"consecutive":1,"lastFail":now,"cooldown":0,"retryUntil":0},
            {"platform":"wy","action":"media","samples":vec![json!({"at":now,"weight":1.0,"ms":5}); 20],"consecutive":0,"lastFail":0,"cooldown":0,"retryUntil":0}
        ]),
    );
    assert_eq!(
        sources.candidates("wy", SourceAction::MusicUrl, SourceRole::Normal)[0].id,
        good.id
    );
    let mut limited = Plan::error(ErrorCode::RateLimited);
    limited.result.as_mut().unwrap_err().0.retry_after_ms = Some(123_000);
    mock.plan("bad", "a", Quality::K320, limited);
    let before = now_ms();
    assert!(
        sources
            .music_url(bad, &track("tx", "a"), Quality::K320)
            .await
            .is_err()
    );
    let status = sources
        .schedule(&bad.id)
        .unwrap()
        .into_iter()
        .find(|s| s.platform == "tx")
        .unwrap();
    assert!(status.retry_until >= before + 123_000 && status.retry_until <= now_ms() + 123_000);
    assert!(!sources.can_call(bad, "tx"));
    assert!(sources.can_call(bad, "wy"));
    sources.shutdown().await;
}

#[tokio::test]
async fn qq音乐与其他平台调度独立生效且支持单边排除与免重装更新() {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::AppState::for_test(dir.path()).await;
    let (sources, mock) = service(
        &state,
        vec![manifest("multi", SourceRole::Normal, false, true, false)],
    )
    .await;
    let patch = |value: serde_json::Value| serde_json::from_value::<InstancePatch>(value).unwrap();
    let first = sources
        .create(create("multi", Some(b"a"), None))
        .await
        .unwrap();
    let second = sources
        .create(create("multi", Some(b"b"), None))
        .await
        .unwrap();
    assert!(first.dispatch.default.enabled && first.dispatch.tx.enabled);
    assert_eq!(first.dispatch.default.tier, 1);
    assert_eq!(first.dispatch.tx.tier, 1);

    let loads_before = mock.state.lock().unwrap().loads.len();
    let key_before = sources.cache_key();
    let fp_before = first.fingerprint.clone();

    // 在 QQ 音乐单独把 first 放第 2 层、改为兜底，其他平台完全不变。
    let updated = sources
        .update(
            &first.id,
            patch(json!({"dispatch":{"tx":{"role":"fallback","tier":2}}})),
        )
        .await
        .unwrap();
    assert_eq!(mock.state.lock().unwrap().loads.len(), loads_before);
    assert_eq!(updated.fingerprint, fp_before);
    assert_ne!(sources.cache_key(), key_before);
    assert_eq!(updated.dispatch.default.role, SourceRole::Normal);
    assert_eq!(updated.dispatch.default.tier, 1);
    assert_eq!(updated.dispatch.tx.role, SourceRole::Fallback);
    assert_eq!(updated.dispatch.tx.tier, 2);

    let wy_normal: Vec<_> = sources
        .candidates("wy", SourceAction::MusicUrl, SourceRole::Normal)
        .into_iter()
        .map(|c| c.id)
        .collect();
    let tx_normal: Vec<_> = sources
        .candidates("tx", SourceAction::MusicUrl, SourceRole::Normal)
        .into_iter()
        .map(|c| c.id)
        .collect();
    let tx_fallback: Vec<_> = sources
        .candidates("tx", SourceAction::MusicUrl, SourceRole::Fallback)
        .into_iter()
        .map(|c| (c.id, c.tier))
        .collect();
    assert_eq!(wy_normal, vec![first.id.clone(), second.id.clone()]);
    assert_eq!(tx_normal, vec![second.id.clone()]);
    assert_eq!(tx_fallback, vec![(first.id.clone(), 2)]);

    // 在 QQ 音乐单边排除 second，仅影响 tx，不影响 wy。
    let excluded_tx = sources
        .update(
            &second.id,
            patch(json!({"dispatch":{"tx":{"enabled":false}}})),
        )
        .await
        .unwrap();
    assert!(excluded_tx.dispatch.default.enabled);
    assert!(!excluded_tx.dispatch.tx.enabled);
    assert!(
        sources
            .candidates("tx", SourceAction::MusicUrl, SourceRole::Normal)
            .is_empty()
    );
    assert_eq!(
        sources
            .candidates("wy", SourceAction::MusicUrl, SourceRole::Normal)
            .len(),
        2
    );

    // 在其他平台单边排除 first，仅影响 wy，不影响 tx 兜底。
    sources
        .update(
            &first.id,
            patch(json!({"dispatch":{"default":{"enabled":false}}})),
        )
        .await
        .unwrap();
    let wy_after: Vec<_> = sources
        .candidates("wy", SourceAction::MusicUrl, SourceRole::Normal)
        .into_iter()
        .map(|c| c.id)
        .collect();
    assert_eq!(wy_after, vec![second.id.clone()]);
    assert_eq!(
        sources
            .candidates("tx", SourceAction::MusicUrl, SourceRole::Fallback)
            .len(),
        1
    );

    // 非法 tx 层级被拒绝且不破坏已有数据。
    let err = sources
        .update(&first.id, patch(json!({"dispatch":{"tx":{"tier":10}}})))
        .await
        .err()
        .unwrap();
    assert_eq!(err.0.code, ErrorCode::BadRequest);
    assert_eq!(sources.record(&first.id).unwrap().tx_tier, 2);

    // 新建时支持传入分区 dispatch。
    let third = sources
        .create(
            serde_json::from_value(json!({
                "pluginId": "multi",
                "payloadB64": STANDARD.encode(b"c"),
                "dispatch": {
                    "default": {"enabled": true, "role": "normal", "tier": 3},
                    "tx": {"enabled": false, "role": "fallback", "tier": 5}
                }
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(third.dispatch.default.tier, 3);
    assert!(!third.dispatch.tx.enabled);
    assert_eq!(third.dispatch.tx.role, SourceRole::Fallback);
    assert_eq!(third.dispatch.tx.tier, 5);

    sources.shutdown().await;
}
