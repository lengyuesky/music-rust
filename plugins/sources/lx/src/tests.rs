use super::*;
use lxsc_plugin_sdk::{
    OutboundClient,
    proto::{Manifest, NetworkConfig, Quality, Settings, TrackArtist},
};

const NORMAL: &str = include_str!("../tests/scripts/normal.js");
const ERRORS: &str = include_str!("../tests/scripts/errors.js");
const ARRAY: &str = include_str!("../tests/scripts/array.js");

fn source() -> LxSource {
    LxSource {
        timing: Timing {
            load: Duration::from_secs(2),
            inited: Duration::from_millis(80),
            music: Duration::from_millis(100),
            media: Duration::from_millis(100),
        },
        ..LxSource::default()
    }
}

fn http() -> HttpClient {
    OutboundClient::new(&NetworkConfig {
        allow_private: true,
        ..NetworkConfig::default()
    })
    .unwrap()
    .into()
}
fn payload(script: &str) -> LoadInstanceRequest {
    LoadInstanceRequest {
        payload_b64: Some(STANDARD.encode(script)),
        fields: Settings::new(),
    }
}
async fn load(source: &LxSource, handle: &str, script: &str) -> PluginResult<LoadInstanceResponse> {
    source
        .load_content(handle, payload(script), http(), Callbacks::default())
        .await
}

fn track() -> Track {
    Track {
        id: Some("tr-wy-186016".into()),
        platform: "wy".into(),
        key: "186016".into(),
        name: "测试曲目".into(),
        artists: vec![TrackArtist {
            name: "测试歌手".into(),
            id: None,
        }],
        album: None,
        duration_ms: 0,
        cover: None,
        qualities: vec![],
        extra: Some(
            json!({"source":"wy","songmid":186016,"name":"测试曲目","singer":"测试歌手","albumName":"专辑","albumId":321,"img":"https://image.example.test/cover","hash":"ABCD","strMediaMid":"media","albumMid":"album","copyrightId":"copy","lrcUrl":"lyric","types":[{"type":"hires"}],"_types":{"hires":{"size":"1MB"}}}),
        ),
    }
}

async fn request(
    source: &LxSource,
    handle: &str,
    track: &Track,
    quality: Quality,
) -> PluginResult<MusicUrlResponse> {
    music_url(
        source
            .request(handle, track, SourceAction::MusicUrl, Some(quality))
            .await?,
    )
}

#[test]
fn 清单符合协议且是多实例普通音源() {
    let manifest: Manifest = serde_json::from_str(include_str!("../plugin.json")).unwrap();
    manifest.validate().unwrap();
    assert_eq!(manifest.id, "lx");
    let source = manifest.source.unwrap();
    assert_eq!(source.role, lxsc_plugin_sdk::proto::SourceRole::Normal);
    assert_eq!(
        source.instances,
        lxsc_plugin_sdk::proto::InstanceMode::Multiple
    );
    assert!(source.instance.fields.is_empty());
    let payload = source.instance.payload.unwrap();
    assert_eq!(payload.accept, [".js"]);
    assert_eq!(payload.max_bytes, MAX_PAYLOAD);
    assert!(payload.url_import);
}

#[test]
fn 元信息只解析头部注释且保留首次声明() {
    let meta = model::parse_meta(
        "\u{feff}// @name 首次\n// @name 重复\n/**\n * @author 作者\n * @version 1.0\n */\nconst x = 1;\n// @description 不是头注释\n",
    );
    assert_eq!(meta.name.as_deref(), Some("首次"));
    assert_eq!(meta.author.as_deref(), Some("作者"));
    assert_eq!(meta.version.as_deref(), Some("1.0"));
    assert_eq!(meta.description, None);
    let script = format!("/*\n{}\n * @name 超出头部\n */", "中".repeat(2000));
    assert_eq!(model::parse_meta(&script).name, None);
}

#[tokio::test]
async fn 对象能力声明归一音质透传新平台并过滤动作() {
    let source = source();
    let output = load(&source, "object", NORMAL).await.unwrap();
    assert_eq!(output.meta.name.as_deref(), Some("全功能离线音源"));
    assert_eq!(output.meta.version.as_deref(), Some("1.2.3"));
    assert_eq!(
        output
            .capabilities
            .iter()
            .map(|v| v.platform.as_str())
            .collect::<Vec<_>>(),
        ["ab12", "wy"]
    );
    let cap = &output.capabilities[1];
    assert_eq!(
        cap.actions,
        [
            SourceAction::MusicUrl,
            SourceAction::Lyric,
            SourceAction::Pic
        ]
    );
    assert_eq!(
        cap.qualities,
        [Quality::K128, Quality::Flac24bit, Quality::Master]
    );
    let result = request(&source, "object", &track(), Quality::Flac24bit)
        .await
        .unwrap();
    assert!(result.url.contains(".hires?"));
    assert!(result.url.contains("id=tr-wy-186016"));
    assert!(result.url.contains("album=321"));
    assert_eq!(result.quality, None);
    source.remove("object").await.unwrap();
}

#[tokio::test]
async fn 数组能力声明同时有标准名时优先标准名() {
    let source = source();
    let output = load(&source, "array", ARRAY).await.unwrap();
    assert_eq!(
        output.capabilities[1].qualities,
        [Quality::K320, Quality::Flac24bit, Quality::AtmosPlus]
    );
    assert_eq!(
        request(&source, "array", &track(), Quality::Flac24bit)
            .await
            .unwrap()
            .url,
        "https://audio.example.test/wy/flac24bit"
    );
    source.remove("array").await.unwrap();
}

#[test]
fn music_info保留扁平私有数据并精确补充meta和id() {
    let track = track();
    let info = model::music_info(&track).unwrap();
    let raw = track.extra.as_ref().unwrap();
    assert_eq!(info["songmid"], 186016);
    assert_eq!(info["meta"]["songId"], "186016");
    assert_eq!(info["meta"]["albumId"], "321");
    assert_eq!(info["meta"]["albumName"], "专辑");
    assert_eq!(info["meta"]["picUrl"], raw["img"]);
    assert_eq!(info["meta"]["hash"], "ABCD");
    for key in ["strMediaMid", "albumMid", "copyrightId", "lrcUrl"] {
        assert_eq!(info["meta"][key], raw[key]);
    }
    assert_eq!(info["meta"]["qualitys"], raw["types"]);
    assert_eq!(info["meta"]["_qualitys"], raw["_types"]);
    assert_eq!(info["id"], "tr-wy-186016");
}

#[tokio::test]
async fn 缺失或非洛雪extra返回bad_request且不进入js() {
    let source = source();
    load(&source, "shape", ERRORS).await.unwrap();
    for extra in [
        None,
        Some(Value::Null),
        Some(json!([])),
        Some(json!({})),
        Some(json!({"source":"kw","songmid":"1"})),
        Some(json!({"source":"wy","songmid":{}})),
    ] {
        let mut track = track();
        track.extra = extra;
        assert_eq!(
            request(&source, "shape", &track, Quality::K320)
                .await
                .unwrap_err()
                .code,
            ErrorCode::BadRequest
        );
    }
    assert_eq!(
        source
            .instance("shape")
            .unwrap()
            .environment
            .call("__calls", vec![], CallOptions::default())
            .await
            .unwrap(),
        0
    );
    source.remove("shape").await.unwrap();
}

#[tokio::test]
async fn 正常歌词与封面输出符合协议() {
    let source = source();
    load(&source, "media", NORMAL).await.unwrap();
    let lyric = lyric(
        source
            .request("media", &track(), SourceAction::Lyric, None)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(lyric.lyric, "[00:00.00]中文歌词");
    assert_eq!(lyric.tlyric.as_deref(), Some("译文"));
    assert_eq!(lyric.rlyric.as_deref(), Some("罗马音"));
    assert_eq!(lyric.lxlyric, None);
    assert_eq!(
        pic(source
            .request("media", &track(), SourceAction::Pic, None)
            .await
            .unwrap())
        .unwrap()
        .url,
        "https://image.example.test/cover.jpg"
    );
    source.remove("media").await.unwrap();
}

#[tokio::test]
async fn 不支持动作和音质不降档也不进入js() {
    let source = source();
    load(&source, "cap", ERRORS).await.unwrap();
    assert_eq!(
        request(&source, "cap", &track(), Quality::Flac24bit)
            .await
            .unwrap_err()
            .code,
        ErrorCode::NoQuality
    );
    assert_eq!(
        source
            .instance("cap")
            .unwrap()
            .environment
            .call("__calls", vec![], CallOptions::default())
            .await
            .unwrap(),
        0
    );
    load(&source, "array", ARRAY).await.unwrap();
    assert_eq!(
        source
            .request("array", &track(), SourceAction::Lyric, None)
            .await
            .unwrap_err()
            .code,
        ErrorCode::Unsupported
    );
    source.remove("cap").await.unwrap();
    source.remove("array").await.unwrap();
}

#[tokio::test]
async fn 每种脚本错误和别名映射且只请求一次音质() {
    let source = source();
    load(&source, "errors", ERRORS).await.unwrap();
    let cases = [
        (Some("ENOQUALITY"), ErrorCode::NoQuality),
        (Some("UNSUPPORTED_QUALITY"), ErrorCode::NoQuality),
        (Some("EAUTH"), ErrorCode::Auth),
        (Some("EUNAUTHORIZED"), ErrorCode::Auth),
        (Some("ERATELIMIT"), ErrorCode::RateLimited),
        (Some("RATE_LIMITED"), ErrorCode::RateLimited),
        (Some("EUPSTREAM"), ErrorCode::Upstream),
        (Some("EINVALIDRESPONSE"), ErrorCode::InvalidResponse),
        (Some("EBUSY"), ErrorCode::Busy),
        (Some("ETIMEDOUT"), ErrorCode::Timeout),
        (Some("ENOENT"), ErrorCode::NotFound),
        (Some("NOT_FOUND"), ErrorCode::NotFound),
        (Some("ENOTFOUND"), ErrorCode::Upstream),
        (Some("ECANCELED"), ErrorCode::Upstream),
        (Some("unknown"), ErrorCode::Upstream),
        (None, ErrorCode::Upstream),
    ];
    for (code, expected) in cases.clone() {
        let mut track = track();
        let extra = track.extra.as_mut().unwrap();
        extra["mode"] = json!("throw");
        extra["code"] = json!(code);
        extra["retryAfter"] = json!(7);
        let error = request(&source, "errors", &track, Quality::K320)
            .await
            .unwrap_err();
        assert_eq!(error.code, expected, "{code:?}");
        assert!(!error.message.contains("签名或密钥"));
        assert_eq!(
            error.retry_after_ms,
            if expected == ErrorCode::RateLimited {
                Some(7000)
            } else {
                None
            }
        );
    }
    assert_eq!(
        source
            .instance("errors")
            .unwrap()
            .environment
            .call("__calls", vec![], CallOptions::default())
            .await
            .unwrap(),
        cases.len()
    );
    source.remove("errors").await.unwrap();
}

#[tokio::test]
async fn retry_after以秒转毫秒并限制到一秒至五分钟() {
    let source = source();
    load(&source, "rate", ERRORS).await.unwrap();
    for (retry, expected) in [
        (None, 1000),
        (Some(-5), 1000),
        (Some(0), 1000),
        (Some(42), 42000),
        (Some(1000), 300000),
    ] {
        let mut track = track();
        track.extra.as_mut().unwrap()["mode"] = json!("throw");
        track.extra.as_mut().unwrap()["code"] = json!("ERATELIMIT");
        track.extra.as_mut().unwrap()["retryAfter"] = json!(retry);
        assert_eq!(
            request(&source, "rate", &track, Quality::K320)
                .await
                .unwrap_err()
                .retry_after_ms,
            Some(expected)
        );
    }
    source.remove("rate").await.unwrap();
}

#[tokio::test]
async fn 返回非法url或非字符串映射invalid_response() {
    let source = source();
    load(&source, "url", ERRORS).await.unwrap();
    for url in [
        "javascript:alert(1)".to_owned(),
        "http:broken".into(),
        "https://".into(),
        "https://[broken".into(),
        "https://example.test/a b".into(),
        format!("https://example.test/{}", "x".repeat(2048)),
    ] {
        let mut track = track();
        track.extra.as_mut().unwrap()["url"] = json!(url);
        assert_eq!(
            request(&source, "url", &track, Quality::K320)
                .await
                .unwrap_err()
                .code,
            ErrorCode::InvalidResponse
        );
    }
    let mut track = track();
    track.extra.as_mut().unwrap()["mode"] = json!("object");
    assert_eq!(
        request(&source, "url", &track, Quality::K320)
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidResponse
    );
    track.extra.as_mut().unwrap()["mode"] = json!("empty");
    assert_eq!(
        lyric(
            source
                .request("url", &track, SourceAction::Lyric, None)
                .await
                .unwrap()
        )
        .unwrap_err()
        .code,
        ErrorCode::InvalidResponse
    );
    source.remove("url").await.unwrap();
}

#[tokio::test]
async fn 等待promise与死循环超时后实例仍可调用() {
    let source = source();
    load(&source, "timeout", ERRORS).await.unwrap();
    for mode in ["never", "loop"] {
        let mut track = track();
        track.extra.as_mut().unwrap()["mode"] = json!(mode);
        assert_eq!(
            request(&source, "timeout", &track, Quality::K320)
                .await
                .unwrap_err()
                .code,
            ErrorCode::Timeout
        );
        assert_eq!(
            request(&source, "timeout", &super::tests::track(), Quality::K320)
                .await
                .unwrap()
                .url,
            "https://audio.example.test/320k"
        );
    }
    source.remove("timeout").await.unwrap();
}

#[tokio::test]
async fn 装载失败覆盖语法执行白名单初始化和空能力且不留半装载状态() {
    let source = source();
    for script in [
        "const = broken",
        "throw new Error('初始化失败')",
        "require('fs')",
        "globalThis.x = 1",
        "lx.send('inited',null)",
        "lx.send('inited',{sources:{}})",
        "lx.send('inited',{sources:{local:['320k']}})",
        "lx.send('inited',{sources:{wy:{type:'video',qualitys:['320k']}}})",
        "lx.send('inited',{sources:{wy:{actions:['unknown'],qualitys:['320k']}}})",
        "__host.inited('not json')",
        "while(true) {}",
    ] {
        let error = load(&source, "bad", script).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::LoadFailed, "{script}");
        assert!(source.instance("bad").is_err());
    }
}

#[tokio::test]
async fn 非法payload缺失字段超限及编码都不能装载() {
    let source = source();
    let cases = [
        LoadInstanceRequest {
            payload_b64: None,
            fields: Settings::new(),
        },
        LoadInstanceRequest {
            payload_b64: Some("invalid!".into()),
            fields: Settings::new(),
        },
        LoadInstanceRequest {
            payload_b64: Some(STANDARD.encode([0xff, 0xfe])),
            fields: Settings::new(),
        },
        payload("  "),
        LoadInstanceRequest {
            payload_b64: Some("A".repeat(MAX_PAYLOAD.div_ceil(3) * 4 + 4)),
            fields: Settings::new(),
        },
        LoadInstanceRequest {
            payload_b64: payload(NORMAL).payload_b64,
            fields: Settings::from_iter([("extra".into(), json!(1))]),
        },
    ];
    for payload in cases {
        assert_eq!(
            source
                .load_content("bad", payload, http(), Callbacks::default())
                .await
                .unwrap_err()
                .code,
            ErrorCode::LoadFailed
        );
        assert!(source.instance("bad").is_err());
    }
}

#[tokio::test]
async fn 脚本信息在执行正文前已可见且支持异步初始化() {
    let source = source();
    let script = r#"/**
 * @name 脚本信息
 * @version 2.0
 */
 if (lx.currentScriptInfo.name !== '脚本信息' || lx.currentScriptInfo.version !== '2.0' || !lx.currentScriptInfo.rawScript.includes('@name')) throw new Error('信息未设置');
 lx.on('request', () => 'https://audio.example.test/info');
 setTimeout(() => lx.send('inited',{sources:{wy:['320k']}}), 10);
 "#;
    assert_eq!(
        load(&source, "info", script)
            .await
            .unwrap()
            .meta
            .name
            .as_deref(),
        Some("脚本信息")
    );
    source.remove("info").await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 卸载会中止进行中的调用且不同句柄不受影响() {
    let source = Arc::new(source());
    load(&source, "old", ERRORS).await.unwrap();
    load(&source, "other", NORMAL).await.unwrap();
    let running = tokio::spawn({
        let source = source.clone();
        async move {
            let mut track = track();
            track.extra.as_mut().unwrap()["mode"] = json!("never");
            request(&source, "old", &track, Quality::K320).await
        }
    });
    while source
        .instance("old")
        .unwrap()
        .environment
        .call("__calls", vec![], CallOptions::default())
        .await
        .unwrap()
        == 0
    {
        tokio::task::yield_now().await;
    }
    source.remove("old").await.unwrap();
    assert_eq!(
        running.await.unwrap().unwrap_err().code,
        ErrorCode::InstanceNotLoaded
    );
    assert!(
        request(&source, "other", &track(), Quality::K128)
            .await
            .is_ok()
    );
    source.remove("other").await.unwrap();
    source.remove("missing").await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 重复装载整体替换并中止旧内容的调用() {
    let source = Arc::new(source());
    load(&source, "same", ERRORS).await.unwrap();
    let old = tokio::spawn({
        let source = source.clone();
        async move {
            let mut track = track();
            track.extra.as_mut().unwrap()["mode"] = json!("never");
            request(&source, "same", &track, Quality::K320).await
        }
    });
    while source
        .instance("same")
        .unwrap()
        .environment
        .call("__calls", vec![], CallOptions::default())
        .await
        .unwrap()
        == 0
    {
        tokio::task::yield_now().await;
    }
    load(&source, "same", NORMAL).await.unwrap();
    assert_eq!(
        old.await.unwrap().unwrap_err().code,
        ErrorCode::InstanceNotLoaded
    );
    assert!(
        request(&source, "same", &track(), Quality::Flac24bit)
            .await
            .unwrap()
            .url
            .contains(".hires?")
    );
    assert!(
        load(&source, "same", "throw new Error('新内容失败')")
            .await
            .is_err()
    );
    assert!(source.instance("same").is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 取消装载future会释放环境并禁止初始化迟到日志() {
    let source = Arc::new(source());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let logs = seen.clone();
    let loading = tokio::spawn({
        let source = source.clone();
        async move {
            source
                .load_content(
                    "partial",
                    payload("setTimeout(() => __host.log('info','不应出现'), 60)"),
                    http(),
                    Callbacks {
                        log: Some(Arc::new(move |_, message| {
                            logs.lock().unwrap().push(message.to_owned())
                        })),
                        ..Callbacks::default()
                    },
                )
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    loading.abort();
    let _ = loading.await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(source.instance("partial").is_err());
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn 插件设置映射到全局闸并钳制不合法范围() {
    assert_eq!(model::gate_config(&Settings::new()), GateConfig::default());
    assert_eq!(
        model::gate_config(&Settings::from_iter([
            ("maxJsConcurrent".into(), json!(0)),
            ("maxJsQueued".into(), json!(9000))
        ])),
        GateConfig {
            max_running: 1,
            max_queued: 8192
        }
    );
}
