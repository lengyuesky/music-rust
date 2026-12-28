use super::*;
use crate::{
    AppState,
    db::PlaybackEvent,
    media,
    media::probe::tests::{HttpAudio, audio, private_network},
    sources::{
        CreateInstance,
        tests::{DownloadLogs, Mock, Plan, create, manifest, service, track},
    },
};
use http::{HeaderMap, header};
use lxsc_proto::{SourceRole, host::PlaybackClient};
use std::{collections::VecDeque, sync::atomic::Ordering};
use tracing::instrument::WithSubscriber;

struct Fixture {
    _dir: tempfile::TempDir,
    state: AppState,
    mock: Arc<Mock>,
}
async fn make_fixture(ids: &[(&str, SourceRole)]) -> Fixture {
    fixture_with_plugins(
        ids.iter()
            .map(|(id, role)| manifest(id, *role, false, false, false))
            .collect(),
    )
    .await
}
async fn fixture_with_plugins(plugins: Vec<lxsc_proto::Manifest>) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::for_test(dir.path()).await;
    let ids: Vec<_> = plugins
        .iter()
        .map(|plugin| (plugin.id.clone(), plugin.source.as_ref().unwrap().role))
        .collect();
    let (sources, mock) = service(&state, plugins).await;
    for (id, role) in ids {
        // 兜底只由管理员指定，不能依赖清单声明。
        let input = CreateInstance {
            role: Some(role),
            ..create(&id, None, None)
        };
        sources.create(input).await.unwrap();
    }
    let state = state.with_sources_for_test(sources);
    private_network(&state.settings).await;
    let mut track = track("wy", "a");
    track.id = Some(track.host_id());
    state
        .db
        .cache_catalog_tracks(vec![track], now_ms())
        .await
        .unwrap();
    Fixture {
        _dir: dir,
        state,
        mock,
    }
}
/// 替换曲库或探测器的播放服务，其余依赖与夹具共用。
fn service_with(state: &AppState, catalog: Catalog, probe: AudioProbe) -> Playback {
    Playback(Arc::new(Services {
        db: state.db.clone(),
        catalog,
        sources: state.sources.clone(),
        outbound: state.outbound.clone(),
        settings: state.settings.clone(),
        probe,
        caches: Arc::new(Mutex::default()),
        configuration: AsyncMutex::new(String::new()),
        flights: Arc::new(Mutex::new(HashMap::new())),
        requests: Admission::new(16, 32, 4),
        media: Admission::new(32, 0, 4),
        tickets: Tickets::default(),
        serial: AtomicI64::new(0),
        started: AtomicBool::new(false),
        stop: CancellationToken::new(),
        tasks: TaskTracker::new(),
    }))
}
fn request(
    quality: Quality,
    delivery: DeliveryPreference,
    purpose: PlaybackPurpose,
    record: bool,
) -> PlaybackPrepareRequest {
    PlaybackPrepareRequest {
        user_id: 1,
        track_id: "tr-wy-a".into(),
        quality: Some(quality),
        delivery,
        purpose,
        record,
        client: PlaybackClient {
            name: "离线测试播放器".into(),
            session: None,
        },
        if_range: None,
    }
}
fn context(method: Method, headers: HeaderMap) -> Arc<ClientRequest> {
    Arc::new(ClientRequest {
        id: "client-test".into(),
        plugin_id: "service".into(),
        method,
        headers,
        client_ip: "127.0.0.1".parse().unwrap(),
        secure: false,
    })
}

struct TransmissionServer {
    url: String,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for TransmissionServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn transmission_server(bytes: Vec<u8>, mode: &'static str) -> TransmissionServer {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/audio", listener.local_addr().unwrap());
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let task = tokio::spawn(async move {
        let mut connections = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                accepted=listener.accept()=>{
                    let (stream,_)=accepted.unwrap(); let bytes=bytes.clone(); let count=count.clone();
                    connections.spawn(async move {
                        let mut io=BufReader::new(stream); let mut head=String::new();
                        loop {
                            let mut line=String::new(); if io.read_line(&mut line).await.unwrap_or(0)==0 { return; }
                            head.push_str(&line); if line == "\r\n" { break; }
                        }
                        if mode == "probe-timeout" { std::future::pending::<()>().await; }
                        let proxy=!head.to_ascii_lowercase().contains("range:");
                        let first=proxy && count.fetch_add(1,Ordering::AcqRel)==0;
                        let status=if first && mode == "limited" { 429 } else { 200 };
                        if io.write_all(format!("HTTP/1.1 {status} OK\r\nContent-Type: audio/mpeg\r\nContent-Length: {}\r\nETag: \"copy-v1\"\r\nConnection: close\r\nRetry-After: 1\r\n\r\n",bytes.len()).as_bytes()).await.is_err() { return; }
                        if first && matches!(mode,"broken"|"held") {
                            let _=io.write_all(&bytes[..bytes.len()/2]).await;
                            if mode == "held" { std::future::pending::<()>().await; }
                        } else { let _=io.write_all(&bytes).await; }
                    });
                }
                Some(result)=connections.join_next(),if !connections.is_empty()=>{ result.unwrap(); }
            }
        }
    });
    TransmissionServer { url, task }
}

fn test_instance_id(state: &AppState) -> String {
    state
        .sources
        .list()
        .unwrap()
        .into_iter()
        .find(|plugin| plugin.id == "normal")
        .unwrap()
        .instances[0]
        .id
        .clone()
}

fn assert_source_test_failure(
    error: &PlaybackError,
    logs: &DownloadLogs,
    id: &str,
    message: &str,
    reason: &str,
    detail: &str,
) {
    assert_eq!(error.0.code, ErrorCode::Unavailable);
    assert_eq!(error.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(error.0.reason.as_deref(), Some(reason));
    assert_eq!(error.0.message, message);
    let logs = logs.text();
    assert_eq!(
        logs.lines()
            .filter(|line| line.contains("音源测试取链失败"))
            .count(),
        1
    );
    for field in [
        "WARN",
        "instance_id",
        id,
        "platform",
        "wy",
        "quality",
        "320k",
        "reason",
        reason,
        "detail",
        detail,
    ] {
        assert!(logs.contains(field), "失败告警缺少安全诊断字段");
    }
    for text in [&error.0.message, &logs] {
        for private in [
            "private-fixture-key",
            "不可信的上游正文",
            "http://",
            "https://",
            "apikey",
            "audio.invalid",
        ] {
            assert!(
                !text.contains(private),
                "失败说明与告警不得含凭据、地址或正文"
            );
        }
    }
}

#[tokio::test]
async fn 测试取链无候选时区分停用未就绪平台与音质并保留_no_source() {
    for (mode, message, detail) in [
        (
            "disabled",
            "该音源实例当前已停用，请先启用后再测试",
            "disabled",
        ),
        (
            "unconfigured",
            "该音源实例尚未就绪，请检查配置与插件状态",
            "not_ready",
        ),
        (
            "platform",
            "该音源实例不支持当前曲目平台（wy）",
            "unsupported_platform",
        ),
        (
            "quality",
            "该音源实例未声明支持所选音质",
            "unsupported_quality",
        ),
    ] {
        let fixture = fixture_with_plugins(vec![manifest(
            "normal",
            SourceRole::Normal,
            false,
            false,
            mode == "unconfigured",
        )])
        .await;
        let state = &fixture.state;
        let id = test_instance_id(state);
        match mode {
            "disabled" => {
                state
                    .sources
                    .update(
                        &id,
                        crate::sources::InstancePatch {
                            enabled: Some(false),
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap();
            }
            "platform" | "quality" => {
                fixture.mock.capabilities(
                    "normal",
                    if mode == "platform" { &["tx"] } else { &["wy"] },
                    &[Quality::Flac],
                );
                fixture.mock.restart("normal");
                state.sources.ensure_ready().await;
            }
            _ => {}
        }
        let logs = DownloadLogs::default();
        let error = state
            .playback
            .test_source(1, &id, "tr-wy-a", Some(Quality::K320))
            .with_subscriber(logs.dispatch())
            .await
            .err()
            .unwrap();
        assert_source_test_failure(&error, &logs, &id, message, "no_source", detail);
        assert!(fixture.mock.calls().is_empty());
        state.playback.shutdown().await;
        state.sources.shutdown().await;
    }
}

#[tokio::test]
async fn 测试取链按协议错误诊断且不泄露原始错误与保持_reason() {
    for (code, message, reason, detail) in [
        (
            ErrorCode::Auth,
            "音源鉴权失败，请检查 API 密钥或凭据是否有效",
            "exhausted",
            "auth",
        ),
        (
            ErrorCode::RateLimited,
            "音源触发限流或额度用尽，请稍后重试",
            "exhausted",
            "rate_limited",
        ),
        (
            ErrorCode::NoQuality,
            "音源未返回该曲目在所选音质下的可用播放地址",
            "exhausted",
            "no_quality",
        ),
        (
            ErrorCode::NotFound,
            "音源未返回该曲目在所选音质下的可用播放地址",
            "exhausted",
            "no_quality",
        ),
        (
            ErrorCode::InvalidResponse,
            "音源返回了无法识别的响应或地址被安全策略拒绝",
            "exhausted",
            "invalid_response",
        ),
        (
            ErrorCode::Timeout,
            "音源取链超时，请检查网络或上游接口响应速度",
            "timeout",
            "timeout",
        ),
        (
            ErrorCode::Upstream,
            "音源上游接口暂不可用或网络请求失败",
            "exhausted",
            "upstream",
        ),
    ] {
        let fixture = make_fixture(&[
            ("normal", SourceRole::Normal),
            ("other", SourceRole::Normal),
        ])
        .await;
        let state = &fixture.state;
        let id = test_instance_id(state);
        let mut plan = Plan::error(code);
        plan.result.as_mut().err().unwrap().0.message =
            "private-fixture-key https://audio.invalid/a?apikey=private-fixture-key 不可信的上游正文".into();
        fixture.mock.plan("normal", "a", Quality::K320, plan);
        let logs = DownloadLogs::default();
        let error = state
            .playback
            .test_source(1, &id, "tr-wy-a", Some(Quality::K320))
            .with_subscriber(logs.dispatch())
            .await
            .err()
            .unwrap();
        assert_source_test_failure(&error, &logs, &id, message, reason, detail);
        assert!(
            fixture
                .mock
                .calls()
                .iter()
                .all(|(plugin, _, _)| plugin == "normal")
        );
        let response = error.into_response();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["error"]["code"], "unavailable");
        assert_eq!(body["error"]["reason"], reason);
        state.playback.shutdown().await;
        state.sources.shutdown().await;
    }
}

#[tokio::test]
async fn 测试取链按白名单细分原因给出具体诊断() {
    for (code, plugin_reason, message) in [
        (
            ErrorCode::Upstream,
            "private_address",
            "音源上游域名解析到了私网或保留地址，已被出站安全策略拦截（常见于代理软件的 fake-ip 模式）；请在设置中允许私网地址，或让该域名解析到真实公网地址",
        ),
        (
            ErrorCode::Upstream,
            "service_unavailable",
            "音源上游服务暂停或正在熔断恢复，请稍后重试",
        ),
        (
            ErrorCode::RateLimited,
            "quota_exhausted",
            "音源调用额度已用尽，请等待额度重置或补充额度",
        ),
    ] {
        let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
        let state = &fixture.state;
        let id = test_instance_id(state);
        let mut plan = Plan::error(code);
        plan.result.as_mut().err().unwrap().0.reason = Some(plugin_reason.into());
        fixture.mock.plan("normal", "a", Quality::K320, plan);
        let logs = DownloadLogs::default();
        let error = state
            .playback
            .test_source(1, &id, "tr-wy-a", Some(Quality::K320))
            .with_subscriber(logs.dispatch())
            .await
            .err()
            .unwrap();
        // 对外 reason 仍是测试接口自己的稳定类别；细分原因只体现在提示与日志 detail。
        assert_source_test_failure(&error, &logs, &id, message, "exhausted", plugin_reason);
        state.playback.shutdown().await;
        state.sources.shutdown().await;
    }
}

#[tokio::test]
async fn 测试取链媒体失败区分非音频解码失败上游状态私网和超时() {
    for (mode, classification, reason, detail) in [
        (
            "non_audio",
            "返回内容不是音频",
            "exhausted",
            "media_probe_non_audio",
        ),
        (
            "invalid_audio",
            "音频解码失败",
            "exhausted",
            "media_probe_invalid_audio",
        ),
        (
            "status",
            "上游 HTTP 状态失败",
            "exhausted",
            "media_probe_upstream_status",
        ),
        (
            "private",
            "私网地址被安全策略拦截",
            "exhausted",
            "media_probe_private_address",
        ),
        ("timeout", "请求超时", "timeout", "media_probe_timeout"),
    ] {
        let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
        let state = &fixture.state;
        fixture
            .mock
            .capabilities("normal", &["wy"], &[Quality::K320]);
        fixture.mock.restart("normal");
        state.sources.ensure_ready().await;
        let id = test_instance_id(state);
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static(if mode == "non_audio" {
                "text/html"
            } else {
                "audio/mpeg"
            }),
        );
        let server = HttpAudio::start(
            "不可信的上游正文 private-fixture-key https://audio.invalid/a?apikey=private-fixture-key".as_bytes().to_vec(),
            if mode == "status" { StatusCode::BAD_GATEWAY } else { StatusCode::OK },
            headers,
        ).await;
        let held = if mode == "timeout" {
            Some(transmission_server(Vec::new(), "probe-timeout").await)
        } else {
            None
        };
        if mode == "private" {
            state
                .settings
                .update(
                    serde_json::json!({"networkAllowPrivate":false})
                        .as_object()
                        .unwrap()
                        .clone(),
                )
                .await
                .unwrap();
        }
        let url = held
            .as_ref()
            .map_or(server.url.as_str(), |held| held.url.as_str());
        fixture
            .mock
            .plan("normal", "a", Quality::K320, Plan::url(url, Duration::ZERO));
        let logs = DownloadLogs::default();
        let error = state
            .playback
            .test_source(1, &id, "tr-wy-a", Some(Quality::K320))
            .with_subscriber(logs.dispatch())
            .await
            .err()
            .unwrap();
        assert_source_test_failure(
            &error,
            &logs,
            &id,
            &format!("音源已返回地址，但音频可播放性验证失败（{classification}）"),
            reason,
            detail,
        );
        assert!(!error.0.message.contains(url));
        assert!(!logs.text().contains(url));
        state.playback.shutdown().await;
        state.sources.shutdown().await;
        server.close().await;
    }
}

#[tokio::test]
async fn 合法未声明低档_192k_可以交付但非_chksz_超档仍拒收() {
    let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
    let state = &fixture.state;
    fixture.mock.capabilities(
        "normal",
        &["wy"],
        &[
            Quality::K128,
            Quality::K320,
            Quality::Flac,
            Quality::Flac24bit,
            Quality::Master,
        ],
    );
    fixture.mock.restart("normal");
    state.sources.ensure_ready().await;
    let id = test_instance_id(state);
    let server = HttpAudio::start(audio("mp3").await, StatusCode::OK, HeaderMap::new()).await;
    let mut plan = Plan::url(&server.url, Duration::ZERO);
    plan.result.as_mut().unwrap().quality = Some(Quality::K192);
    fixture.mock.plan("normal", "a", Quality::K320, plan);
    let tested = state
        .playback
        .test_source(1, &id, "tr-wy-a", Some(Quality::K320))
        .await
        .unwrap();
    assert_eq!(tested.media.quality, Quality::K192);
    assert_eq!(tested.media.delivery, MediaDelivery::Proxy);
    assert_eq!(fixture.mock.calls().len(), 1);
    let mut plan = Plan::url(&server.url, Duration::ZERO);
    plan.result.as_mut().unwrap().quality = Some(Quality::Flac);
    fixture.mock.plan("normal", "a", Quality::K320, plan);
    let logs = DownloadLogs::default();
    let error = state
        .playback
        .test_source(1, &id, "tr-wy-a", Some(Quality::K320))
        .with_subscriber(logs.dispatch())
        .await
        .err()
        .unwrap();
    assert_source_test_failure(
        &error,
        &logs,
        &id,
        "音源返回了无法识别的响应或地址被安全策略拒绝",
        "exhausted",
        "quality_above_request",
    );
    let status = state.sources.schedule(&id).unwrap().remove(0);
    assert_eq!(status.action, "musicUrl");
    assert_eq!(
        (status.success, status.failed, status.consecutive_failures),
        (1, 1, 1)
    );
    state.playback.shutdown().await;
    state.sources.shutdown().await;
    server.close().await;
}

#[test]
fn 测试失败诊断采用尾部关键事件并对白名单外文本脱敏() {
    let error = PlaybackError::unavailable("exhausted");
    let mut events = vec![
        PlaybackEvent {
            stage: "music_url".into(),
            error: Some("auth".into()),
            ..Default::default()
        },
        PlaybackEvent {
            stage: "music_url".into(),
            ..Default::default()
        },
        PlaybackEvent {
            stage: "media_probe".into(),
            error: Some("non_audio".into()),
            ..Default::default()
        },
    ];
    let (message, detail) = selection::test_failure_diagnostic(&error, &events);
    assert!(message.contains("返回内容不是音频"));
    assert_eq!(detail, "media_probe_non_audio");
    events.push(PlaybackEvent {
        stage: "attempt".into(),
        error: Some("budget_timeout".into()),
        ..Default::default()
    });
    let (message, detail) = selection::test_failure_diagnostic(&error, &events);
    assert_eq!(message, "音源取链超时，请检查网络或上游接口响应速度");
    assert_eq!(detail, "budget_timeout");
    for stage in ["music_url", "media_probe", "不可信的上游正文"] {
        let events = [PlaybackEvent {
            stage: stage.into(),
            error: Some("private-fixture-key https://audio.invalid/?apikey=private-fixture-key 不可信的上游正文".into()),
            ..Default::default()
        }];
        let (message, detail) = selection::test_failure_diagnostic(&error, &events);
        for text in [message.as_str(), detail] {
            assert!(!text.contains("private-fixture-key"));
            assert!(!text.contains("http"));
            assert!(!text.contains("不可信的上游正文"));
        }
    }
}

#[tokio::test]
async fn 测试取链本机准入忙仍为_503_busy_且带_retry_after() {
    let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
    let state = &fixture.state;
    let id = test_instance_id(state);
    let mut permits = Vec::new();
    for _ in 0..4 {
        permits.push(state.playback.0.requests.acquire(1).await.unwrap());
    }
    let logs = DownloadLogs::default();
    let error = state
        .playback
        .test_source(1, &id, "tr-wy-a", Some(Quality::K320))
        .with_subscriber(logs.dispatch())
        .await
        .err()
        .unwrap();
    assert_eq!(error.0.code, ErrorCode::Busy);
    assert!(error.0.reason.is_none());
    assert_eq!(error.0.retry_after_ms, Some(2000));
    let response = error.into_response();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers()[header::RETRY_AFTER], "2");
    let logs = logs.text();
    for field in [
        "音源测试取链失败",
        "instance_id",
        id.as_str(),
        "platform",
        "wy",
        "reason",
        "busy",
    ] {
        assert!(logs.contains(field));
    }
    assert!(!logs.contains("http"));
    assert!(fixture.mock.calls().is_empty());
    drop(permits);
    state.playback.shutdown().await;
    state.sources.shutdown().await;
}

#[tokio::test]
async fn 测试取链早期失败不把任意请求文本带入告警() {
    let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
    let state = &fixture.state;
    let id = test_instance_id(state);
    let private = "https://audio.invalid/a?apikey=private-fixture-key 不可信的上游正文";
    for (instance, track_id, code) in [
        (private, private, ErrorCode::NotFound),
        (id.as_str(), private, ErrorCode::BadRequest),
    ] {
        let logs = DownloadLogs::default();
        let error = state
            .playback
            .test_source(1, instance, track_id, Some(Quality::K320))
            .with_subscriber(logs.dispatch())
            .await
            .err()
            .unwrap();
        assert_eq!(error.0.code, code);
        assert!(logs.text().contains("音源测试取链失败"));
        for text in [&error.0.message, &logs.text()] {
            for forbidden in [
                private,
                "https://",
                "apikey",
                "private-fixture-key",
                "不可信的上游正文",
            ] {
                assert!(!text.contains(forbidden));
            }
        }
    }
    assert!(fixture.mock.calls().is_empty());
    state.playback.shutdown().await;
    state.sources.shutdown().await;
}

#[tokio::test]
async fn 上游代理断流必须报传输错误并作废坏直链且留下中断诊断() {
    let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
    let state = &fixture.state;
    let server = transmission_server(audio("mp3").await, "broken").await;
    fixture.mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::ZERO),
    );
    let context = context(Method::GET, HeaderMap::new());
    let prepared = state
        .playback
        .prepare(
            request(
                Quality::K320,
                DeliveryPreference::Proxy,
                PlaybackPurpose::Stream,
                true,
            ),
            Some("service"),
            context.clone(),
        )
        .await
        .unwrap();
    let response = media::deliver_audio(
        state,
        media::DeliveryRequest {
            ticket: prepared.ticket,
            client_request: context.clone(),
            disposition: None,
        },
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .is_err()
    );
    state.playback.0.tasks.close();
    state.playback.0.tasks.wait().await;
    let (logs, _) = state
        .db
        .playback_logs(Some(1), 50, 0, now_ms())
        .await
        .unwrap();
    assert_eq!(logs[0].outcome.as_deref(), Some("interrupted"));
    let events = state
        .db
        .playback_log_detail(logs[0].id, Some(1), now_ms())
        .await
        .unwrap()
        .unwrap()
        .1;
    assert!(events.iter().any(|event| event.stage == "proxy_copy"
        && matches!(event.error.as_deref(), Some("upstream_read" | "early_eof"))));
    let candidate = state
        .sources
        .candidates(
            "wy",
            lxsc_proto::source::SourceAction::MusicUrl,
            SourceRole::Normal,
        )
        .remove(0);
    assert!(
        state
            .sources
            .schedule(&candidate.id)
            .unwrap()
            .iter()
            .any(|status| status.action == "musicUrl" && status.failed == 1)
    );
    let recovered = state
        .playback
        .prepare(
            request(
                Quality::K320,
                DeliveryPreference::Proxy,
                PlaybackPurpose::Stream,
                false,
            ),
            Some("service"),
            context.clone(),
        )
        .await
        .unwrap();
    assert_eq!(fixture.mock.calls().len(), 2);
    let response = media::deliver_audio(
        state,
        media::DeliveryRequest {
            ticket: recovered.ticket,
            client_request: context,
            disposition: None,
        },
    )
    .await;
    assert!(
        !axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap()
            .is_empty()
    );
    state.playback.shutdown().await;
    state.sources.shutdown().await;
}

#[tokio::test]
async fn 下游放弃代理仅记中断不惩罚音源且传输准入释放() {
    use http_body_util::BodyExt;
    let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
    let state = &fixture.state;
    let server = transmission_server(audio("mp3").await, "held").await;
    fixture.mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::from_millis(30)),
    );
    let context = context(Method::GET, HeaderMap::new());
    let prepared = state
        .playback
        .prepare(
            request(
                Quality::K320,
                DeliveryPreference::Proxy,
                PlaybackPurpose::Stream,
                true,
            ),
            Some("service"),
            context.clone(),
        )
        .await
        .unwrap();
    let response = media::deliver_audio(
        state,
        media::DeliveryRequest {
            ticket: prepared.ticket,
            client_request: context,
            disposition: None,
        },
    )
    .await;
    let mut body = response.into_body();
    let (logs, _) = state
        .db
        .playback_logs(Some(1), 50, 0, now_ms())
        .await
        .unwrap();
    let id = logs[0].id;
    let detail = || async {
        state
            .db
            .playback_log_detail(id, Some(1), now_ms())
            .await
            .unwrap()
            .unwrap()
    };
    let (_, events) = detail().await;
    assert!(events.iter().any(|event| event.stage == "proxy_response"));
    assert!(
        !events
            .iter()
            .any(|event| event.stage == "proxy_first_frame")
    );
    let frame = tokio::time::timeout(Duration::from_secs(2), body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(frame.data_ref().is_some_and(|chunk| !chunk.is_empty()));
    drop(frame);
    // 上游仍保持连接，首帧诊断应已可读，并且包含取链耗时。
    state.playback.0.tasks.close();
    state.playback.0.tasks.wait().await;
    state.playback.0.tasks.reopen();
    let (log, events) = detail().await;
    assert_eq!(log.outcome.as_deref(), Some("prepared"));
    let first = events.last().unwrap();
    assert_eq!(first.stage, "proxy_first_frame");
    assert!(first.elapsed_ms.unwrap() >= 30);
    assert_eq!(first.status.as_deref(), Some("200"));
    assert_eq!(first.instance_id, log.instance_id);
    assert_eq!(first.quality, log.quality);
    assert_eq!(first.cached, log.cached);
    drop(body);
    state.playback.0.tasks.close();
    state.playback.0.tasks.wait().await;
    let (log, events) = detail().await;
    assert_eq!(log.outcome.as_deref(), Some("interrupted"));
    assert_eq!(
        events
            .iter()
            .filter(|event| event.stage == "proxy_first_frame")
            .count(),
        1
    );
    assert!(
        events
            .iter()
            .any(|event| event.error.as_deref() == Some("client_cancelled"))
    );
    let candidate = state
        .sources
        .candidates(
            "wy",
            lxsc_proto::source::SourceAction::MusicUrl,
            SourceRole::Normal,
        )
        .remove(0);
    assert!(
        state
            .sources
            .schedule(&candidate.id)
            .unwrap()
            .iter()
            .filter(|status| status.action == "musicUrl")
            .all(|status| status.failed == 0)
    );
    let permit = state.playback.0.media.acquire(1).await.unwrap();
    drop(permit);
    state.playback.shutdown().await;
    state.sources.shutdown().await;
}

#[tokio::test]
async fn 严格下载时上游限流仍报_502_并暂停音源而非误报客户端_416() {
    let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
    let state = &fixture.state;
    let server = transmission_server(audio("mp3").await, "limited").await;
    fixture.mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::ZERO),
    );
    let error = state
        .playback
        .prepare(
            request(
                Quality::K320,
                DeliveryPreference::Proxy,
                PlaybackPurpose::Download,
                false,
            ),
            Some("service"),
            context(Method::GET, HeaderMap::new()),
        )
        .await
        .unwrap_err();
    assert_eq!(error.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(error.0.reason.as_deref(), Some("exhausted"));
    let candidate = state
        .sources
        .candidates(
            "wy",
            lxsc_proto::source::SourceAction::MusicUrl,
            SourceRole::Normal,
        )
        .remove(0);
    assert!(!state.sources.can_call(&candidate, "wy"));
    state.playback.shutdown().await;
    state.sources.shutdown().await;
}

#[tokio::test]
async fn 音质等待冷启动最多半秒且取消高档在途调用不记失败() {
    let fixture = make_fixture(&[("high", SourceRole::Normal), ("low", SourceRole::Normal)]).await;
    let state = &fixture.state;
    fixture.mock.capabilities("high", &["wy"], &[Quality::Flac]);
    fixture.mock.capabilities("low", &["wy"], &[Quality::K320]);
    // 能力是在装载时取得，重启两个 mock 进程让运行记录与声明一致。
    fixture.mock.restart("high");
    fixture.mock.restart("low");
    state.sources.ensure_ready().await;
    let server = HttpAudio::start(audio("mp3").await, StatusCode::OK, HeaderMap::new()).await;
    fixture.mock.plan(
        "high",
        "a",
        Quality::Flac,
        Plan::url(&server.url, Duration::from_secs(2)),
    );
    fixture.mock.plan(
        "low",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::from_millis(10)),
    );
    let started = Instant::now();
    let prepared = state
        .playback
        .prepare(
            request(
                Quality::Flac,
                DeliveryPreference::Auto,
                PlaybackPurpose::Stream,
                false,
            ),
            Some("service"),
            context(Method::GET, HeaderMap::new()),
        )
        .await
        .unwrap();
    assert_eq!(prepared.media.quality, Quality::K320);
    assert!(started.elapsed() >= Duration::from_millis(500));
    assert!(started.elapsed() < Duration::from_millis(1200));
    state.playback.0.tasks.close();
    state.playback.0.tasks.wait().await;
    let high = state
        .sources
        .candidates(
            "wy",
            lxsc_proto::source::SourceAction::MusicUrl,
            SourceRole::Normal,
        )
        .into_iter()
        .find(|candidate| candidate.plugin_id == "high")
        .unwrap();
    assert!(
        state
            .sources
            .schedule(&high.id)
            .unwrap()
            .iter()
            .all(|status| status.failed == 0)
    );
    assert_eq!(
        state
            .sources
            .call_statistics(&high.id, 1)
            .unwrap()
            .total
            .cancelled,
        1
    );
    state.playback.shutdown().await;
    state.sources.shutdown().await;
}

#[tokio::test]
async fn 主力暂时失败也转入兜底但只有确定失败才写换源结论() {
    let temporary = [
        Plan::error(ErrorCode::RateLimited),
        Plan::error(ErrorCode::Upstream),
        Plan::error(ErrorCode::Unavailable),
        Plan::error(ErrorCode::Busy),
        Plan::error(ErrorCode::Timeout),
        // 端口关闭：取链成功但音频地址连不上。
        Plan::url("http://127.0.0.1:9/audio", Duration::ZERO),
    ];
    let definite = [Plan::error(ErrorCode::NotFound)];
    for (plan, remembered) in temporary
        .into_iter()
        .map(|plan| (plan, false))
        .chain(definite.into_iter().map(|plan| (plan, true)))
    {
        let fixture = make_fixture(&[
            ("normal", SourceRole::Normal),
            ("fallback", SourceRole::Fallback),
        ])
        .await;
        let state = &fixture.state;
        fixture.mock.plan("normal", "a", Quality::K320, plan);
        let server = HttpAudio::start(audio("mp3").await, StatusCode::OK, HeaderMap::new()).await;
        fixture.mock.plan(
            "fallback",
            "a",
            Quality::K320,
            Plan::url(&server.url, Duration::ZERO),
        );
        let prepared = state
            .playback
            .prepare(
                request(
                    Quality::K320,
                    DeliveryPreference::Auto,
                    PlaybackPurpose::Stream,
                    false,
                ),
                Some("service"),
                context(Method::GET, HeaderMap::new()),
            )
            .await
            .unwrap();
        let ticket = state
            .playback
            .consume_ticket(&prepared.ticket, Some("service"), None)
            .unwrap();
        assert_eq!(ticket.selected.candidate.plugin_id, "fallback");
        assert_eq!(fixture.mock.calls()[0].0, "normal");
        // 同一平台的直链会按原曲 ID 读取，临时故障也不能让这条路径长期跳过恢复的主力。
        let cached = state
            .db
            .playback_url(
                state.playback.fingerprint(),
                "tr-wy-a".into(),
                Quality::K320,
                now_ms() + 10_000,
            )
            .await
            .unwrap();
        assert_eq!(cached.is_some(), remembered);
        // 暂时失败若写入结论，这首歌之后半小时都会跳过已经恢复的主力。
        assert_eq!(
            state
                .playback
                .0
                .caches
                .lock()
                .unwrap()
                .substitutes
                .values()
                .any(|conclusion| conclusion.kind == cache::Substitute::Fallback),
            remembered
        );
        state.playback.shutdown().await;
        state.sources.shutdown().await;
        server.close().await;
    }
}

/// 只用本地合成 FLAC。原平台停在取链，另一平台有同名同歌手、同时长的版本。
async fn cross_fixture(extra: &[(&str, SourceRole)]) -> (Fixture, Playback, HttpAudio) {
    let mut plugins = vec![("home", SourceRole::Normal), ("cross", SourceRole::Normal)];
    plugins.extend_from_slice(extra);
    let fixture = make_fixture(&plugins).await;
    let state = &fixture.state;
    let mut headers = HeaderMap::new();
    headers.insert(header::ETAG, HeaderValue::from_static(r#""cross-v1""#));
    let server = HttpAudio::start(audio("flac").await, StatusCode::OK, headers).await;
    for (id, _) in plugins {
        let platform = if id == "cross" { "tx" } else { "wy" };
        fixture.mock.capabilities(id, &[platform], &[Quality::Flac]);
        fixture.mock.restart(id);
        if id != "cross" {
            fixture.mock.plan(
                id,
                "a",
                Quality::Flac,
                Plan::url(&server.url, Duration::from_secs(20)),
            );
        }
    }
    state.sources.ensure_ready().await;
    fixture.mock.plan(
        "cross",
        "b",
        Quality::Flac,
        Plan::url(&server.url, Duration::from_millis(40)),
    );
    let catalog = crate::catalog::cross_catalog(state.db.clone(), vec![track("tx", "b")]);
    let service = service_with(state, catalog, AudioProbe::new(state.outbound.clone()));
    (fixture, service, server)
}

#[tokio::test]
async fn amcfy_冷启动同档换源且强制跳转的_head_和_get_复用验证() {
    for first in [Method::GET, Method::HEAD] {
        let (fixture, service, server) = cross_fixture(&[]).await;
        let state = &fixture.state;
        state.settings.update(serde_json::json!({
            "sourceConcurrency": 2, "sourceSelection": "quality", "streamMode": "force_redirect"
        }).as_object().unwrap().clone()).await.unwrap();
        let prepare = async |method: Method| {
            let mut input = request(
                Quality::Flac,
                DeliveryPreference::Auto,
                PlaybackPurpose::Stream,
                method == Method::GET,
            );
            input.client.name = "Amcfy".into();
            let response = service
                .prepare(
                    input,
                    Some("service"),
                    context(method.clone(), HeaderMap::new()),
                )
                .await
                .unwrap();
            assert_eq!(response.media.delivery, MediaDelivery::Redirect);
            assert_eq!(response.media.content_type, "audio/flac");
            let ticket = service
                .consume_ticket(&response.ticket, Some("service"), None)
                .unwrap();
            assert_eq!(ticket.method, method);
            assert_eq!(ticket.selected.quality, Quality::Flac);
            ticket.selected
        };
        let started = Instant::now();
        let selected = prepare(first.clone()).await;
        assert_eq!(selected.track.host_id(), "tr-tx-b");
        assert!(!selected.cached);
        let elapsed = started.elapsed();
        assert!(
            (Duration::from_millis(500)..Duration::from_secs(3)).contains(&elapsed),
            "{elapsed:?}"
        );
        if first == Method::HEAD {
            let get = prepare(Method::GET).await;
            assert!(get.cached);
            assert_eq!(get.created_at, selected.created_at);
        }
        eprintln!(
            "Amcfy {first} 首次准备 {elapsed:?}，全程 {:?}",
            started.elapsed()
        );
        assert_eq!(fixture.mock.calls().len(), 2);
        assert_eq!(fixture.mock.maximum.load(Ordering::Acquire), 2);
        assert_eq!(fixture.mock.in_flight.load(Ordering::Acquire), 0);
        assert_eq!(server.requests.load(Ordering::Acquire), 1);
        let (logs, _) = state
            .db
            .playback_logs(Some(1), 10, 0, now_ms())
            .await
            .unwrap();
        assert_eq!(logs.len(), 1);
        let (_, events) = state
            .db
            .playback_log_detail(logs[0].id, Some(1), now_ms())
            .await
            .unwrap()
            .unwrap();
        let count = |stage| events.iter().filter(|event| event.stage == stage).count();
        assert_eq!(count("cross_hedge"), usize::from(first == Method::GET));
        assert_eq!(count("cross_search"), usize::from(first == Method::GET));
        assert_eq!(
            count("substitute_cache"),
            usize::from(first == Method::HEAD)
        );
        {
            let mut caches = service.0.caches.lock().unwrap();
            assert!(caches.exhausted.is_empty());
            assert!(caches.platform_stalls.is_empty());
            let key = &selected.origin_key;
            let hint = caches.conclusion(key, Quality::Flac, now_ms()).unwrap();
            assert!(hint.kind == cache::Substitute::CacheOnly);
            assert!(caches.conclusion(key, Quality::K320, now_ms()).is_none());
            assert!(
                caches
                    .conclusion(key, Quality::Flac, now_ms() + 5000)
                    .is_none()
            );
            caches.substitutes.get_mut(key).unwrap().until = now_ms();
        }
        fixture.mock.plan(
            "home",
            "a",
            Quality::Flac,
            Plan::url(&server.url, Duration::ZERO),
        );
        assert_eq!(prepare(Method::GET).await.track.host_id(), "tr-wy-a");
        assert_eq!(fixture.mock.calls().len(), 3);
        service.shutdown().await;
        service.0.catalog.shutdown().await;
        state.sources.shutdown().await;
        server.close().await;
    }
}

#[tokio::test]
async fn amcfy_换源提示到期后续读仍用已交付版本而新起播可回原平台() {
    let (fixture, service, cross) = cross_fixture(&[]).await;
    let home = HttpAudio::start(audio("flac").await, StatusCode::OK, HeaderMap::new()).await;
    fixture
        .state
        .settings
        .update(
            serde_json::json!({
                "sourceConcurrency": 2, "streamMode": "force_redirect"
            })
            .as_object()
            .unwrap()
            .clone(),
        )
        .await
        .unwrap();
    let deliver = async |method: Method, headers: HeaderMap, session: &str| {
        let mut input = request(
            Quality::Flac,
            DeliveryPreference::Auto,
            PlaybackPurpose::Stream,
            method == Method::GET,
        );
        input.client.name = "Amcfy".into();
        input.client.session = Some(session.into());
        let prepared = service
            .prepare(input, Some("service"), context(method, headers))
            .await
            .unwrap();
        assert_eq!(prepared.media.delivery, MediaDelivery::Redirect);
        let ticket = service
            .consume_ticket(&prepared.ticket, Some("service"), None)
            .unwrap();
        let selected = ticket.selected.clone();
        service.finish_redirect(ticket, true).await;
        selected
    };
    let range = |value| {
        let mut headers = HeaderMap::new();
        headers.insert(header::RANGE, HeaderValue::from_static(value));
        headers
    };
    let first = deliver(Method::GET, range("bytes=0-"), "one").await;
    assert_eq!(first.url, cross.url);
    assert!(first.media.length.is_some_and(|length| length > 4096));
    assert_eq!(
        deliver(Method::GET, HeaderMap::new(), "three").await.url,
        cross.url
    );
    // 让共享的 5 秒提示到期，但已经交付的音频本身仍有效。
    service
        .0
        .caches
        .lock()
        .unwrap()
        .substitutes
        .get_mut(&first.origin_key)
        .unwrap()
        .until = now_ms();
    fixture.mock.plan(
        "home",
        "a",
        Quality::Flac,
        Plan::url(&home.url, Duration::ZERO),
    );
    assert_eq!(
        deliver(Method::GET, HeaderMap::new(), "two").await.url,
        home.url
    );
    assert_eq!(
        deliver(Method::GET, range("bytes=4096-"), "one").await.url,
        cross.url
    );
    assert_eq!(
        deliver(Method::HEAD, HeaderMap::new(), "one").await.url,
        cross.url
    );
    // 携带当前版本校验器的零偏移请求仍是续读，移除校验器才重新选源。
    let mut resumed = range("bytes=0-");
    let etag = first.media.etag.as_deref().unwrap();
    resumed.insert(header::IF_RANGE, HeaderValue::from_str(etag).unwrap());
    assert_eq!(deliver(Method::GET, resumed, "one").await.url, cross.url);
    assert_eq!(
        deliver(Method::GET, range("bytes=0-"), "one").await.url,
        home.url
    );
    assert_eq!(
        deliver(Method::GET, range("bytes=-128"), "one").await.url,
        home.url
    );

    // 同一曲目缓存已换成另一个地址。旧会话不能把它当作已交付的版本来续读。
    let mut replacement = first.cache_entry();
    replacement.url = format!("{}?changed", cross.url);
    replacement.created_at = service.next_serial();
    replacement.expires_at = now_ms() + 60_000;
    let db = &fixture.state.db;
    assert!(
        db.put_playback_url(service.fingerprint(), replacement, now_ms())
            .await
            .unwrap()
    );
    let probes = cross.requests.load(Ordering::Acquire);
    assert_eq!(
        deliver(Method::GET, range("bytes=4096-"), "three")
            .await
            .url,
        home.url
    );
    assert_eq!(cross.requests.load(Ordering::Acquire), probes);
    let (logs, _) = db.playback_logs(Some(1), 1, 0, now_ms()).await.unwrap();
    let (_, events) = db
        .playback_log_detail(logs[0].id, Some(1), now_ms())
        .await
        .unwrap()
        .unwrap();
    assert!(!events.iter().any(|event| event.stage == "substitute_cache"));
    assert_eq!(fixture.mock.calls().len(), 3);
    service.shutdown().await;
    service.0.catalog.shutdown().await;
    fixture.state.sources.shutdown().await;
    cross.close().await;
    home.close().await;
}

async fn recent_events(state: &AppState, offset: i64) -> Vec<PlaybackEvent> {
    let (logs, _) = state
        .db
        .playback_logs(Some(1), 1, offset, now_ms())
        .await
        .unwrap();
    state
        .db
        .playback_log_detail(logs[0].id, Some(1), now_ms())
        .await
        .unwrap()
        .unwrap()
        .1
}

#[tokio::test]
async fn 直链重试切歌返回只用缓存_再次起播仍能换链() {
    let fixture =
        make_fixture(&[("first", SourceRole::Normal), ("other", SourceRole::Normal)]).await;
    let state = &fixture.state;
    let mut second_track = track("wy", "b");
    second_track.id = Some(second_track.host_id());
    state
        .db
        .cache_catalog_tracks(vec![second_track], now_ms())
        .await
        .unwrap();
    let server = HttpAudio::start(audio("flac").await, StatusCode::OK, HeaderMap::new()).await;
    let second = format!("{}?b", server.url);
    let alternate = format!("{}?alternate", server.url);
    for (key, url) in [("a", &server.url), ("b", &second)] {
        fixture
            .mock
            .plan("first", key, Quality::Flac, Plan::url(url, Duration::ZERO));
    }
    let a = request(
        Quality::Flac,
        DeliveryPreference::Auto,
        PlaybackPurpose::Stream,
        true,
    );
    let mut b = a.clone();
    b.track_id = "tr-wy-b".into();
    let prepare = async |input: &PlaybackPrepareRequest, client: Arc<ClientRequest>| {
        state
            .playback
            .prepare(input.clone(), None, client)
            .await
            .unwrap()
            .ticket
    };
    let get = async |input: &PlaybackPrepareRequest, range: Option<&str>| {
        let mut headers = HeaderMap::new();
        if let Some(value) = range {
            headers.insert(header::RANGE, HeaderValue::from_str(value).unwrap());
        }
        let client = context(Method::GET, headers);
        let ticket = prepare(input, client.clone()).await;
        let response = media::deliver_web_audio(state, &ticket, 1, &client, None).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        response.headers()[header::LOCATION].clone()
    };
    assert_eq!(get(&a, None).await, server.url);
    let mut headers = HeaderMap::new();
    headers.insert(header::RANGE, HeaderValue::from_static("bytes=44-"));
    let segment = context(Method::GET, headers);
    let old_segment = prepare(&a, segment.clone()).await;
    assert_eq!(get(&b, None).await, second);
    fixture.mock.plan(
        "other",
        "a",
        Quality::Flac,
        Plan::url(&alternate, Duration::ZERO),
    );
    let before = fixture.mock.calls().len();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(get(&a, None).await, server.url);
    assert_eq!(fixture.mock.calls().len(), before);

    // 上一轮已准备好的续读晚于新 A 交付，即使地址相同也不能结束新一轮重试。
    let response = media::deliver_web_audio(state, &old_segment, 1, &segment, None).await;
    assert_eq!(response.headers()[header::LOCATION], server.url);

    // 仅准备、预检、首段探针和另一客户端的 B 起播都不能打断本机的 A 重试。
    let abandoned = prepare(&b, context(Method::GET, HeaderMap::new())).await;
    state.playback.0.tickets.expire_now(&abandoned);
    state.playback.expire_tickets().await;
    let client = context(Method::HEAD, HeaderMap::new());
    let head = prepare(&b, client.clone()).await;
    let response = media::deliver_web_audio(state, &head, 1, &client, None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(get(&b, Some("bytes=0-1")).await, second);
    let mut other = b.clone();
    other.client.session = Some("other".into());
    assert_eq!(get(&other, None).await, second);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut headers = HeaderMap::new();
    headers.insert(header::RANGE, HeaderValue::from_static("bytes=0-"));
    let client = context(Method::GET, headers);
    let retry = prepare(&a, client.clone()).await;
    assert_eq!(fixture.mock.calls().len(), before + 1);

    // 切到 B 时，上一轮 A 的换链票据还在路上。迟到的交付仍可供续读，
    // 但再次点 A 时不应被它触发又一次换链。
    assert_eq!(get(&b, None).await, second);
    let response = media::deliver_web_audio(state, &retry, 1, &client, None).await;
    assert_eq!(response.headers()[header::LOCATION], alternate);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(get(&a, None).await, alternate);
    let events = recent_events(state, 0).await;
    assert!(!events.iter().any(|event| event.stage == "redirect_retry"));
    assert_eq!(get(&b, None).await, second);
    assert_eq!(get(&a, Some("bytes=44-")).await, alternate);
    assert_eq!(fixture.mock.calls().len(), before + 1);

    // 反过来，若新 A 已经交付，旧 A 换链票据不能覆盖新起播的续读地址。
    let mut a = a;
    a.client.session = Some("late".into());
    b.client.session = a.client.session.clone();
    assert_eq!(get(&a, None).await, server.url);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let old = prepare(&a, client.clone()).await;
    assert_eq!(get(&b, None).await, second);
    assert_eq!(get(&a, None).await, server.url);
    let response = media::deliver_web_audio(state, &old, 1, &client, None).await;
    assert_eq!(response.headers()[header::LOCATION], alternate);
    assert_eq!(get(&a, Some("bytes=44-")).await, server.url);

    // 首次起播前就准备的分段尚未见过 A。切到 B 再返回后，它只能属于第一轮 A。
    a.client.session = Some("early-segment".into());
    b.client.session = a.client.session.clone();
    let early = prepare(&a, segment.clone()).await;
    let before = fixture.mock.calls().len();
    assert_eq!(get(&a, None).await, server.url);
    assert_eq!(get(&b, None).await, second);
    assert_eq!(get(&a, None).await, server.url);
    let response = media::deliver_web_audio(state, &early, 1, &segment, None).await;
    assert_eq!(response.status(), StatusCode::FOUND);
    assert_eq!(response.headers()[header::LOCATION], server.url);
    assert_eq!(fixture.mock.calls().len(), before);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let location = get(&a, None).await;
    let events = recent_events(state, 0).await;
    for stage in ["redirect_start", "redirect_retry", "redirect_alternative"] {
        assert_eq!(
            events.iter().filter(|e| e.stage == stage).count(),
            1,
            "{stage}"
        );
    }
    assert_eq!(fixture.mock.calls().len(), before + 1);
    assert_eq!(location, alternate);
    state.playback.shutdown().await;
    state.sources.shutdown().await;
    server.close().await;
}

#[tokio::test]
async fn 直链重试只认已交付的起播_并发只换一次_续播不重新请求原链() {
    let fixture =
        make_fixture(&[("first", SourceRole::Normal), ("other", SourceRole::Normal)]).await;
    let state = &fixture.state;
    let bytes = audio("flac").await;
    let past_end = format!("bytes={}-", bytes.len());
    let first = HttpAudio::start(bytes.clone(), StatusCode::OK, HeaderMap::new()).await;
    let mut headers = HeaderMap::new();
    headers.insert(header::ETAG, HeaderValue::from_static(r#""alternate""#));
    let other = HttpAudio::start(bytes, StatusCode::OK, headers).await;
    fixture.mock.plan(
        "first",
        "a",
        Quality::Flac,
        Plan::url(&first.url, Duration::ZERO),
    );
    fixture.mock.plan(
        "other",
        "a",
        Quality::Flac,
        Plan::url(&other.url, Duration::from_secs(10)),
    );
    let input = request(
        Quality::Flac,
        DeliveryPreference::Auto,
        PlaybackPurpose::Stream,
        true,
    );
    let prepare = async |range: Option<&str>| {
        let mut headers = HeaderMap::new();
        if let Some(value) = range {
            headers.insert(header::RANGE, HeaderValue::from_str(value).unwrap());
        }
        let client = context(Method::GET, headers);
        let prepared = state
            .playback
            .prepare(input.clone(), None, client.clone())
            .await
            .unwrap();
        (prepared.ticket, client)
    };
    let deliver = async |(ticket, client): (String, Arc<ClientRequest>)| {
        let response = media::deliver_web_audio(state, &ticket, 1, &client, None).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        response.headers()[header::LOCATION].clone()
    };
    let abandoned = prepare(None).await;
    state.playback.0.tickets.expire_now(&abandoned.0);
    state.playback.expire_tickets().await;
    fixture.mock.plan(
        "other",
        "a",
        Quality::Flac,
        Plan::url(&other.url, Duration::from_millis(80)),
    );
    // 并发准备的分段在起播之后交付，也要结束本轮重试计时。
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (start, part) = tokio::join!(prepare(None), prepare(Some("bytes=44-")));
    assert_eq!(deliver(start).await, first.url);
    assert_eq!(deliver(part).await, first.url);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(deliver(prepare(None).await).await, first.url);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(deliver(prepare(Some("bytes=0-1")).await).await, first.url);
    // 起点恰好等于文件长度，无法读到任何字节，仍应保留下一次换链机会。
    assert_eq!(deliver(prepare(Some(&past_end)).await).await, first.url);
    let before = fixture.mock.calls().len();
    let (a, b) = tokio::join!(prepare(None), prepare(Some("bytes=0-")));
    assert_eq!(fixture.mock.calls().len(), before + 1);
    for offset in [0, 1] {
        let events = recent_events(state, offset).await;
        for stage in ["music_url_start", "music_url", "redirect_alternative"] {
            assert_eq!(
                events.iter().filter(|e| e.stage == stage).count(),
                1,
                "{stage}"
            );
        }
    }
    // 换链票据尚未交付，短探针与原地址的续读均不应使票据失效。
    assert_eq!(deliver(prepare(Some("bytes=0-1")).await).await, first.url);
    assert_eq!(deliver(prepare(Some("bytes=44-")).await).await, first.url);
    assert_eq!(deliver(a).await, other.url);
    assert_eq!(deliver(b).await, other.url);
    let client = context(Method::HEAD, HeaderMap::new());
    let head = state
        .playback
        .prepare(input.clone(), None, client.clone())
        .await
        .unwrap();
    assert_eq!(head.media.delivery, MediaDelivery::Proxy);
    let response = media::deliver_web_audio(state, &head.ticket, 1, &client, None).await;
    assert_eq!(response.headers()[header::ETAG], r#""alternate""#);
    first.close().await;
    state.playback.0.caches.lock().unwrap().probes.clear();
    assert_eq!(deliver(prepare(Some("bytes=-128")).await).await, other.url);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(deliver(prepare(None).await).await, other.url);
    assert_eq!(fixture.mock.calls().len(), before + 1);
    // 其他实例返回相同地址，正常耗尽候选不能记作超时。
    fixture.mock.plan(
        "first",
        "a",
        Quality::Flac,
        Plan::url(&other.url, Duration::ZERO),
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(deliver(prepare(None).await).await, other.url);
    let events = recent_events(state, 0).await;
    assert!(
        events
            .iter()
            .any(|e| e.stage == "redirect_reuse" && e.error.is_none())
    );
    state.playback.shutdown().await;
    state.sources.shutdown().await;
    other.close().await;
}

#[tokio::test]
async fn 直链重试忽略相同地址和降档_超时后沿用原链并限制反复取链() {
    let fixture = make_fixture(&[
        ("main", SourceRole::Normal),
        ("copy", SourceRole::Normal),
        ("slow", SourceRole::Normal),
        ("lower", SourceRole::Normal),
    ])
    .await;
    let state = &fixture.state;
    let bytes = audio("flac").await;
    let server = HttpAudio::start(bytes.clone(), StatusCode::OK, HeaderMap::new()).await;
    let lower = HttpAudio::start(bytes, StatusCode::OK, HeaderMap::new()).await;
    fixture.mock.plan(
        "main",
        "a",
        Quality::Flac,
        Plan::url(&server.url, Duration::ZERO),
    );
    for id in ["copy", "slow", "lower"] {
        fixture.mock.plan(
            id,
            "a",
            Quality::Flac,
            Plan::url(&server.url, Duration::from_secs(10)),
        );
    }
    let start = async || {
        let client = context(Method::GET, HeaderMap::new());
        let input = request(
            Quality::Flac,
            DeliveryPreference::Auto,
            PlaybackPurpose::Stream,
            true,
        );
        let prepared = state
            .playback
            .prepare(input, None, client.clone())
            .await
            .unwrap();
        let response = media::deliver_web_audio(state, &prepared.ticket, 1, &client, None).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(response.headers()[header::LOCATION], server.url);
    };
    start().await;
    fixture.mock.plan(
        "copy",
        "a",
        Quality::Flac,
        Plan::url(&server.url, Duration::ZERO),
    );
    let mut downgraded = Plan::url(&lower.url, Duration::ZERO);
    downgraded.result.as_mut().unwrap().quality = Some(Quality::K320);
    fixture.mock.plan("lower", "a", Quality::Flac, downgraded);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let before = fixture.mock.calls().len();
    let slow = source_candidate(state, "slow");
    let counts = || state.sources.call_statistics(&slow.id, 1).unwrap().total;
    let baseline = counts();
    // 第一个请求在慢源仍在途时取消，等待者应继续原尝试，不能重新取三次链。
    tokio::time::timeout(Duration::from_secs(3), async {
        let cancelled = tokio::time::timeout(Duration::from_millis(650), start());
        let waiter = async {
            while fixture.mock.in_flight.load(Ordering::Acquire) == 0 {
                tokio::task::yield_now().await;
            }
            start().await;
        };
        let (result, ()) = tokio::join!(cancelled, waiter);
        assert!(result.is_err());
    })
    .await
    .unwrap();
    assert_eq!(fixture.mock.calls().len(), before + 3);
    assert_eq!(fixture.mock.in_flight.load(Ordering::Acquire), 0);
    // 共享的换链预算耗尽只取消一次在途取链，慢源的失败计数应保持原值。
    let after = counts();
    assert_eq!(after.cancelled, baseline.cancelled + 1);
    assert_eq!(after.failed, baseline.failed);
    assert!(
        state
            .sources
            .schedule(&slow.id)
            .unwrap()
            .iter()
            .all(|s| s.failed == 0)
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    start().await;
    assert_eq!(fixture.mock.calls().len(), before + 3);
    state.playback.shutdown().await;
    let (logs, _) = state
        .db
        .playback_logs(Some(1), 5, 0, now_ms())
        .await
        .unwrap();
    assert!(
        logs.iter()
            .filter(|log| log.outcome.as_deref() == Some("success"))
            .all(|log| log.quality.as_deref() == Some("flac"))
    );
    let (cancelled, partial) = state
        .db
        .playback_log_detail(logs[2].id, Some(1), now_ms())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cancelled.outcome.as_deref(), Some("interrupted"));
    assert!(partial.iter().any(|e| e.stage == "music_url_start"));
    assert!(!partial.iter().any(|e| e.stage == "redirect_reuse"));
    let (_, events) = state
        .db
        .playback_log_detail(logs[1].id, Some(1), now_ms())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e.stage == "music_url_start")
            .count(),
        3
    );
    assert!(
        events.iter().any(|e| {
            e.stage == "redirect_reuse" && e.error.as_deref() == Some("budget_timeout")
        })
    );
    assert!(
        events
            .iter()
            .any(|e| e.stage == "redirect" && e.elapsed_ms >= Some(1100))
    );
    state.sources.shutdown().await;
    server.close().await;
    lower.close().await;
}

#[tokio::test]
async fn 提前换源满并发时只替换一路且失败后可重试原平台() {
    for success in [true, false] {
        let (fixture, service, server) = cross_fixture(&[("spare", SourceRole::Normal)]).await;
        if !success {
            fixture.mock.plan(
                "home",
                "a",
                Quality::Flac,
                Plan::url(&server.url, Duration::from_millis(850)),
            );
            fixture.mock.plan(
                "cross",
                "b",
                Quality::Flac,
                Plan::error(ErrorCode::NotFound),
            );
        }
        let options = attempt_options(&fixture.state, 2);
        let events = TraceEvents::default();
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            service.resolve(
                track("wy", "a"),
                Quality::Flac,
                options.clone(),
                events.clone(),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(result.track.platform, if success { "tx" } else { "wy" });
        let calls = fixture.mock.calls();
        assert_eq!(calls.iter().filter(|c| c.0 == "cross").count(), 1);
        assert_eq!(calls.len(), if success { 3 } else { 4 });
        assert_eq!(
            events
                .snapshot()
                .iter()
                .filter(|e| e.stage == "source_replaced")
                .count(),
            1
        );
        assert_eq!(fixture.mock.maximum.load(Ordering::Acquire), 2);
        assert_eq!(fixture.mock.in_flight.load(Ordering::Acquire), 0);
        assert_eq!(options.gate.available_permits(), 2);
        service.shutdown().await;
        service.0.catalog.shutdown().await;
        fixture.state.sources.shutdown().await;
        server.close().await;
    }
}

#[tokio::test]
async fn 提前换源验音后自动降档要等在途高档且预算到期保留可播结果() {
    for home_succeeds in [true, false] {
        let (fixture, service, server) = cross_fixture(&[("fallback", SourceRole::Fallback)]).await;
        let mut lower = Plan::url(&server.url, Duration::ZERO);
        lower.result.as_mut().unwrap().quality = Some(Quality::K320);
        fixture.mock.plan("cross", "b", Quality::Flac, lower);
        if home_succeeds {
            fixture.mock.plan(
                "home",
                "a",
                Quality::Flac,
                Plan::url(&server.url, Duration::from_millis(700)),
            );
        }
        let events = TraceEvents::default();
        let options = Options {
            selection: SourceSelection::Quality,
            normal_limit: Duration::from_millis(950),
            ttl: 60,
            ..attempt_options(&fixture.state, 2)
        };
        service.sync_configuration().await.unwrap();
        let selected = service
            .resolve(track("wy", "a"), Quality::Flac, options, events.clone())
            .await
            .unwrap();
        assert_eq!(
            selected.quality,
            if home_succeeds {
                Quality::Flac
            } else {
                Quality::K320
            }
        );
        assert_eq!(fixture.mock.calls().len(), 2);
        let cached = fixture
            .state
            .db
            .playback_url(
                service.fingerprint(),
                selected.track.host_id(),
                Quality::Flac,
                now_ms(),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cached.resolved_quality, selected.quality);
        let discarded = if home_succeeds { "tr-tx-b" } else { "tr-wy-a" };
        assert!(
            fixture
                .state
                .db
                .playback_url(
                    service.fingerprint(),
                    discarded.into(),
                    Quality::Flac,
                    now_ms()
                )
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            events
                .snapshot()
                .iter()
                .any(|event| event.stage == "media_probe"
                    && event.quality.as_deref() == Some("320k"))
        );
        service.shutdown().await;
        service.0.catalog.shutdown().await;
        fixture.state.sources.shutdown().await;
        server.close().await;
    }
}

#[tokio::test]
async fn 提前换源跳过快速命中与单路播放及预取() {
    let (fixture, service, server) = cross_fixture(&[]).await;
    for (concurrency, prefetch, delay) in [(2, false, 0), (1, false, 600), (1, true, 600)] {
        fixture.mock.plan(
            "home",
            "a",
            Quality::Flac,
            Plan::url(&server.url, Duration::from_millis(delay)),
        );
        let events = TraceEvents::default();
        let options = Options {
            prefetch,
            ..attempt_options(&fixture.state, concurrency)
        };
        let selected = service
            .resolve(track("wy", "a"), Quality::Flac, options, events.clone())
            .await
            .unwrap();
        assert_eq!(selected.track.platform, "wy");
        assert!(
            events
                .snapshot()
                .iter()
                .all(|event| !event.stage.starts_with("cross_"))
        );
    }
    assert_eq!(fixture.mock.calls().len(), 3);
    service.shutdown().await;
    service.0.catalog.shutdown().await;
    fixture.state.sources.shutdown().await;
    server.close().await;
}

#[tokio::test]
async fn 提前换源时只有原平台确定失败才能写长期结论() {
    for (error, permanent) in [(ErrorCode::RateLimited, false), (ErrorCode::NotFound, true)] {
        let (fixture, service, server) = cross_fixture(&[]).await;
        fixture
            .mock
            .plan("home", "a", Quality::Flac, Plan::error(error));
        let options = Options {
            mode: StreamMode::ForceRedirect,
            ttl: 600,
            ..attempt_options(&fixture.state, 2)
        };
        let selected = service
            .resolve(
                track("wy", "a"),
                Quality::Flac,
                options,
                TraceEvents::default(),
            )
            .await
            .unwrap();
        assert_eq!(selected.track.platform, "tx");
        {
            let caches = service.0.caches.lock().unwrap();
            let later = now_ms() + 10_000;
            assert_eq!(
                caches
                    .conclusion(&selected.origin_key, Quality::Flac, later)
                    .is_some(),
                permanent
            );
            assert_eq!(
                caches.exhausted(&selected.origin_key, Quality::Flac.rank(), later),
                permanent
            );
        }
        service.shutdown().await;
        service.0.catalog.shutdown().await;
        fixture.state.sources.shutdown().await;
        server.close().await;
    }
}

#[tokio::test]
async fn 主力阶段超过上限即中止并把已搜到的换源曲目交给兜底() {
    let fixture = make_fixture(&[
        ("normal", SourceRole::Normal),
        ("fallback", SourceRole::Fallback),
    ])
    .await;
    let state = &fixture.state;
    fixture
        .mock
        .capabilities("fallback", &["tx"], &[Quality::K320]);
    fixture.mock.restart("fallback");
    state.sources.ensure_ready().await;
    let server = HttpAudio::start(audio("wav").await, StatusCode::OK, HeaderMap::new()).await;
    // 本平台确定没有；换到 tx 的同名曲目时主力一直不回应，兜底只支持 tx。
    fixture.mock.plan(
        "normal",
        "b",
        Quality::K320,
        Plan::url(&server.url, Duration::from_secs(20)),
    );
    fixture.mock.plan(
        "fallback",
        "b",
        Quality::K320,
        Plan::url(&server.url, Duration::ZERO),
    );
    let catalog = crate::catalog::cross_catalog(state.db.clone(), vec![track("tx", "b")]);
    let service = service_with(
        state,
        catalog.clone(),
        AudioProbe::new(state.outbound.clone()),
    );
    let limit = Duration::from_millis(400);
    let options = Options {
        normal_limit: limit,
        ..attempt_options(state, 2)
    };
    let events = TraceEvents::default();
    let started = Instant::now();
    let selected = service
        .resolve(
            track("wy", "a"),
            Quality::K320,
            options.clone(),
            events.clone(),
        )
        .await
        .unwrap();
    assert!(started.elapsed() >= limit && started.elapsed() < Duration::from_secs(3));
    assert_eq!(selected.candidate.plugin_id, "fallback");
    assert_eq!(selected.track.host_id(), "tr-tx-b");
    assert_eq!(fixture.mock.in_flight.load(Ordering::Acquire), 0);
    let stages: Vec<_> = events.snapshot().into_iter().map(|e| e.stage).collect();
    let timeout = stages.iter().position(|s| s == "normal_timeout").unwrap();
    let fallback = stages.iter().position(|s| s == "fallback").unwrap();
    assert!(timeout < fallback, "{stages:?}");
    assert!(service.0.caches.lock().unwrap().substitutes.is_empty());

    // 没有兜底时不设上限，主力可以用完整个准备预算。
    state
        .sources
        .update(
            &instance_id(state, "fallback"),
            serde_json::from_value(serde_json::json!({"enabled":false})).unwrap(),
        )
        .await
        .unwrap();
    fixture.mock.plan(
        "normal",
        "b",
        Quality::K320,
        Plan::url(&server.url, Duration::from_millis(900)),
    );
    let events = TraceEvents::default();
    let selected = service
        .resolve(
            track("wy", "a"),
            Quality::K320,
            Options {
                fingerprint: state.playback.fingerprint(),
                ..options
            },
            events.clone(),
        )
        .await
        .unwrap();
    assert_eq!(selected.candidate.plugin_id, "normal");
    assert!(
        events
            .snapshot()
            .iter()
            .all(|event| event.stage != "normal_timeout")
    );
    service.shutdown().await;
    catalog.shutdown().await;
    state.sources.shutdown().await;
    server.close().await;
}

#[tokio::test]
async fn 本机无法解码时不消耗兜底() {
    let server = HttpAudio::start(audio("wav").await, StatusCode::OK, HeaderMap::new()).await;
    for busy in [false, true] {
        let fixture = make_fixture(&[
            ("normal", SourceRole::Normal),
            ("fallback", SourceRole::Fallback),
        ])
        .await;
        let state = &fixture.state;
        for plugin in ["normal", "fallback"] {
            fixture.mock.plan(
                plugin,
                "a",
                Quality::K320,
                Plan::url(&server.url, Duration::ZERO),
            );
        }
        let probe = AudioProbe::new(state.outbound.clone());
        let service = service_with(
            state,
            state.catalog.clone(),
            if busy {
                probe.with_slots(0)
            } else {
                probe.with_program(fixture._dir.path().join("missing-ffmpeg"))
            },
        );
        let error = service
            .prepare(
                request(
                    Quality::K320,
                    DeliveryPreference::Auto,
                    PlaybackPurpose::Stream,
                    false,
                ),
                Some("service"),
                context(Method::GET, HeaderMap::new()),
            )
            .await
            .unwrap_err();
        if busy {
            assert_eq!(error.0.code, ErrorCode::Busy);
        } else {
            assert_eq!(error.0.reason.as_deref(), Some("decoder_unavailable"));
        }
        assert!(
            fixture
                .mock
                .calls()
                .iter()
                .all(|(plugin, _, _)| plugin == "normal")
        );
        service.shutdown().await;
        state.sources.shutdown().await;
    }
    server.close().await;
}

#[tokio::test]
async fn 总预算取消保留已开始的取链阶段并记_timeout_而非静默惩罚() {
    let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
    let state = &fixture.state;
    fixture.mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::url("https://media.invalid/a", Duration::from_secs(10)),
    );
    let deadline = Instant::now() + Duration::from_millis(600);
    let prepare = state.playback.prepare_request(
        request(
            Quality::K320,
            DeliveryPreference::Auto,
            PlaybackPurpose::Stream,
            true,
        ),
        Some("service"),
        context(Method::GET, HeaderMap::new()),
        deadline,
    );
    assert!(tokio::time::timeout_at(deadline, prepare).await.is_err());
    state.playback.0.tasks.close();
    state.playback.0.tasks.wait().await;
    let (logs, _) = state
        .db
        .playback_logs(Some(1), 50, 0, now_ms())
        .await
        .unwrap();
    assert_eq!(logs[0].outcome.as_deref(), Some("failed"));
    let events = state
        .db
        .playback_log_detail(logs[0].id, Some(1), now_ms())
        .await
        .unwrap()
        .unwrap()
        .1;
    assert!(events.iter().any(|event| event.stage == "music_url_start"));
    assert!(
        events
            .iter()
            .any(|event| event.stage == "prepare" && event.error.as_deref() == Some("timeout"))
    );
    let candidate = state
        .sources
        .candidates(
            "wy",
            lxsc_proto::source::SourceAction::MusicUrl,
            SourceRole::Normal,
        )
        .remove(0);
    assert!(
        state
            .sources
            .schedule(&candidate.id)
            .unwrap()
            .iter()
            .all(|status| status.failed == 0)
    );
    assert_eq!(
        state
            .sources
            .call_statistics(&candidate.id, 1)
            .unwrap()
            .total
            .cancelled,
        1
    );
    state.playback.shutdown().await;
    state.sources.shutdown().await;
}

#[test]
fn 音质链尊重声明且特殊同档不互降并归一化_hires() {
    use selection::{cache_ttl, quality_chain};
    let declared = [
        Quality::Master,
        Quality::Atmos,
        Quality::Flac24bit,
        Quality::Flac,
        Quality::K320,
        Quality::K128,
    ];
    assert_eq!(
        quality_chain(Quality::Atmos, &declared, &[]),
        vec![
            Quality::Atmos,
            Quality::Flac24bit,
            Quality::Flac,
            Quality::K320,
            Quality::K128
        ]
    );
    assert_eq!(
        quality_chain(Quality::K320, &declared, &[Quality::K320, Quality::K128]),
        vec![Quality::K320, Quality::K128]
    );
    assert_eq!(
        serde_json::from_str::<Quality>("\"hires\"").unwrap(),
        Quality::Flac24bit
    );
    assert_eq!(
        cache_ttl(0, Quality::K320, Quality::K320, "wy", SourceRole::Normal),
        None
    );
    assert_eq!(
        cache_ttl(-1, Quality::K320, Quality::K320, "wy", SourceRole::Normal),
        Some(None)
    );
    assert_eq!(
        cache_ttl(-1, Quality::Flac, Quality::K320, "wy", SourceRole::Normal),
        Some(Some(300_000))
    );
    assert_eq!(
        cache_ttl(-1, Quality::K320, Quality::K320, "tx", SourceRole::Normal),
        Some(Some(60_000))
    );
    assert_eq!(
        cache_ttl(-1, Quality::K320, Quality::K320, "wy", SourceRole::Fallback),
        Some(Some(600_000))
    );
}

#[tokio::test]
async fn 预取成功后正常播放复用缓存() {
    let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
    let user = fixture
        .state
        .db
        .create_user(
            "listener".into(),
            fixture.state.secret_box.encrypt("password").unwrap(),
            false,
            Quality::K320,
        )
        .await
        .unwrap();
    let server = HttpAudio::start(audio("mp3").await, StatusCode::OK, HeaderMap::new()).await;
    fixture.mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::ZERO),
    );
    let outcome = fixture
        .state
        .playback
        .prefetch(
            user.id,
            "tr-wy-a".into(),
            Some(Quality::K320),
            context(Method::GET, HeaderMap::new()),
        )
        .await
        .unwrap();
    assert!(outcome.warmed);
    let probes_after_prefetch = server.requests.load(Ordering::Relaxed);
    assert!(probes_after_prefetch > 0);
    let prepared = fixture
        .state
        .playback
        .prepare(
            request(
                Quality::K320,
                DeliveryPreference::Auto,
                PlaybackPurpose::Stream,
                false,
            ),
            Some("service"),
            context(Method::GET, HeaderMap::new()),
        )
        .await
        .unwrap();
    assert_eq!(fixture.mock.calls().len(), 1);
    assert_eq!(
        server.requests.load(Ordering::Relaxed),
        probes_after_prefetch,
        "缓存命中后不应再次探测上游音频"
    );
    assert!(
        fixture
            .state
            .playback
            .consume_ticket(&prepared.ticket, Some("service"), None)
            .unwrap()
            .selected
            .cached
    );
    fixture.state.playback.shutdown().await;
    fixture.state.sources.shutdown().await;
}

#[tokio::test]
async fn ttl关闭时预取跳过上游() {
    let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
    fixture
        .state
        .settings
        .update(
            serde_json::json!({"urlCacheTTL": 0})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await
        .unwrap();
    let outcome = fixture
        .state
        .playback
        .prefetch(
            1,
            "tr-wy-a".into(),
            Some(Quality::K320),
            context(Method::GET, HeaderMap::new()),
        )
        .await
        .unwrap();
    assert!(!outcome.warmed && !outcome.cached);
    assert!(fixture.mock.calls().is_empty());
    fixture.state.playback.shutdown().await;
    fixture.state.sources.shutdown().await;
}

#[tokio::test]
async fn 预取来源失败不影响调度且不缓存播放失败结论() {
    let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
    let user = fixture
        .state
        .db
        .create_user(
            "listener".into(),
            fixture.state.secret_box.encrypt("password").unwrap(),
            false,
            Quality::K320,
        )
        .await
        .unwrap();
    fixture.mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::error(ErrorCode::Unavailable),
    );
    assert!(
        fixture
            .state
            .playback
            .prefetch(
                user.id,
                "tr-wy-a".into(),
                Some(Quality::K320),
                context(Method::GET, HeaderMap::new())
            )
            .await
            .is_err()
    );
    let id = instance_id(&fixture.state, "normal");
    assert!(fixture.state.sources.schedule(&id).unwrap().is_empty());
    let server = HttpAudio::start(audio("mp3").await, StatusCode::OK, HeaderMap::new()).await;
    fixture.mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::ZERO),
    );
    let prepared = fixture
        .state
        .playback
        .prepare(
            request(
                Quality::K320,
                DeliveryPreference::Auto,
                PlaybackPurpose::Stream,
                false,
            ),
            Some("service"),
            context(Method::GET, HeaderMap::new()),
        )
        .await;
    assert!(prepared.is_ok());
    assert_eq!(fixture.mock.calls().len(), 2);
    fixture.state.playback.shutdown().await;
    fixture.state.sources.shutdown().await;
}

#[tokio::test]
async fn 同曲同音质并发合并且配置变化作废直链() {
    let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
    let state = &fixture.state;
    let server = HttpAudio::start(audio("mp3").await, StatusCode::OK, HeaderMap::new()).await;
    fixture.mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::from_millis(150)),
    );
    let prepare = || {
        state.playback.prepare(
            request(
                Quality::K320,
                DeliveryPreference::Auto,
                PlaybackPurpose::Stream,
                false,
            ),
            Some("service"),
            context(Method::GET, HeaderMap::new()),
        )
    };
    let (a, b, c) = tokio::join!(prepare(), prepare(), prepare());
    assert!(a.is_ok() && b.is_ok() && c.is_ok());
    assert_eq!(fixture.mock.calls().len(), 1);
    assert!(fixture.mock.maximum.load(Ordering::Acquire) <= 1);
    let cached = prepare().await.unwrap();
    assert_eq!(fixture.mock.calls().len(), 1);
    let selected = state
        .playback
        .consume_ticket(&cached.ticket, Some("service"), None)
        .unwrap();
    assert!(selected.selected.cached);
    state
        .settings
        .update(
            serde_json::json!({"sourceSelection":"speed"})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await
        .unwrap();
    assert!(prepare().await.is_ok());
    assert_eq!(fixture.mock.calls().len(), 2);
    state.playback.shutdown().await;
    state.sources.shutdown().await;
    server.close().await;
}

#[tokio::test]
async fn 音质优先等待在途较高音质而速度优先立即选择低档() {
    let fixture = make_fixture(&[("high", SourceRole::Normal), ("fast", SourceRole::Normal)]).await;
    let state = &fixture.state;
    fixture.mock.capabilities("high", &["wy"], &[Quality::Flac]);
    fixture.mock.capabilities("fast", &["wy"], &[Quality::K128]);
    for plugin in ["high", "fast"] {
        let instance = state
            .sources
            .list()
            .unwrap()
            .into_iter()
            .find(|p| p.id == plugin)
            .unwrap()
            .instances
            .remove(0);
        state
            .sources
            .update(
                &instance.id,
                crate::sources::InstancePatch {
                    fields: serde_json::json!({"label":"新能力"})
                        .as_object()
                        .unwrap()
                        .clone(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }
    let server = HttpAudio::start(audio("mp3").await, StatusCode::OK, HeaderMap::new()).await;
    fixture.mock.plan(
        "high",
        "a",
        Quality::Flac,
        Plan::url(&server.url, Duration::from_millis(350)),
    );
    fixture.mock.plan(
        "fast",
        "a",
        Quality::K128,
        Plan::url(&server.url, Duration::from_millis(20)),
    );
    state
        .settings
        .update(
            serde_json::json!({"urlCacheTTL":0,"sourceConcurrency":2})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await
        .unwrap();
    let response = state
        .playback
        .prepare(
            request(
                Quality::Flac,
                DeliveryPreference::Auto,
                PlaybackPurpose::Stream,
                false,
            ),
            Some("service"),
            context(Method::GET, HeaderMap::new()),
        )
        .await
        .unwrap();
    assert_eq!(response.media.quality, Quality::Flac);
    state
        .settings
        .update(
            serde_json::json!({"sourceSelection":"speed"})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await
        .unwrap();
    let response = state
        .playback
        .prepare(
            request(
                Quality::Flac,
                DeliveryPreference::Auto,
                PlaybackPurpose::Stream,
                false,
            ),
            Some("service"),
            context(Method::GET, HeaderMap::new()),
        )
        .await
        .unwrap();
    assert_eq!(response.media.quality, Quality::K128);
    assert!(fixture.mock.maximum.load(Ordering::Acquire) <= 2);
    state.playback.0.tasks.close();
    state.playback.0.tasks.wait().await;
    assert_eq!(fixture.mock.in_flight.load(Ordering::Acquire), 0);
    let high = state
        .sources
        .list()
        .unwrap()
        .into_iter()
        .find(|p| p.id == "high")
        .unwrap()
        .instances
        .remove(0);
    assert!(
        state
            .sources
            .schedule(&high.id)
            .unwrap()
            .iter()
            .all(|s| s.failed == 0)
    );
    state.playback.shutdown().await;
    state.sources.shutdown().await;
    server.close().await;
}

#[tokio::test]
async fn 源内降档后成功以及所有_normal_失败才顺序兜底() {
    let fixture = make_fixture(&[
        ("normal", SourceRole::Normal),
        ("fallback-a", SourceRole::Fallback),
        ("fallback-b", SourceRole::Fallback),
    ])
    .await;
    let state = &fixture.state;
    let server = HttpAudio::start(audio("mp3").await, StatusCode::OK, HeaderMap::new()).await;
    fixture.mock.plan(
        "normal",
        "a",
        Quality::Flac,
        Plan::error(ErrorCode::NoQuality),
    );
    fixture.mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::ZERO),
    );
    let first = state
        .playback
        .prepare(
            request(
                Quality::Flac,
                DeliveryPreference::Auto,
                PlaybackPurpose::Stream,
                false,
            ),
            Some("service"),
            context(Method::GET, HeaderMap::new()),
        )
        .await
        .unwrap();
    assert_eq!(first.media.quality, Quality::K320);
    assert_eq!(
        fixture
            .mock
            .calls()
            .iter()
            .map(|(_, _, q)| *q)
            .collect::<Vec<_>>(),
        vec![Quality::Flac, Quality::K320]
    );
    state
        .settings
        .update(
            serde_json::json!({"urlCacheTTL":0})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await
        .unwrap();
    fixture.mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::error(ErrorCode::NotFound),
    );
    fixture.mock.plan(
        "fallback-a",
        "a",
        Quality::K320,
        Plan::error(ErrorCode::NotFound),
    );
    fixture.mock.plan(
        "fallback-b",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::ZERO),
    );
    let second = state
        .playback
        .prepare(
            request(
                Quality::K320,
                DeliveryPreference::Auto,
                PlaybackPurpose::Stream,
                false,
            ),
            Some("service"),
            context(Method::GET, HeaderMap::new()),
        )
        .await
        .unwrap();
    let ticket = state
        .playback
        .consume_ticket(&second.ticket, Some("service"), None)
        .unwrap();
    assert_eq!(ticket.selected.candidate.plugin_id, "fallback-b");
    let calls = fixture.mock.calls();
    let a = calls
        .iter()
        .position(|(p, _, _)| p == "fallback-a")
        .unwrap();
    let b = calls
        .iter()
        .position(|(p, _, _)| p == "fallback-b")
        .unwrap();
    assert!(a < b);
    assert!(calls[..a].iter().all(|(p, _, _)| p == "normal"));
    for p in state
        .sources
        .list()
        .unwrap()
        .into_iter()
        .filter(|p| p.instances[0].role == SourceRole::Fallback)
    {
        assert!(
            state
                .sources
                .schedule(&p.instances[0].id)
                .unwrap()
                .is_empty()
        );
    }
    state.playback.shutdown().await;
    state.sources.shutdown().await;
    server.close().await;
}

#[tokio::test]
async fn 最后等待者取消撤销取链且不会记强失败() {
    let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
    let state = &fixture.state;
    fixture.mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::url("http://127.0.0.1:9/audio", Duration::from_secs(20)),
    );
    let service = state.playback.clone();
    let task = tokio::spawn(async move {
        service
            .prepare(
                request(
                    Quality::K320,
                    DeliveryPreference::Auto,
                    PlaybackPurpose::Stream,
                    false,
                ),
                Some("service"),
                context(Method::GET, HeaderMap::new()),
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while fixture.mock.in_flight.load(Ordering::Acquire) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    task.abort();
    let _ = task.await;
    state.playback.0.tasks.close();
    state.playback.0.tasks.wait().await;
    assert_eq!(fixture.mock.in_flight.load(Ordering::Acquire), 0);
    let instance = &state.sources.list().unwrap()[0].instances[0];
    assert!(state.sources.schedule(&instance.id).unwrap().is_empty());
    state.playback.shutdown().await;
    state.sources.shutdown().await;
}

#[tokio::test]
async fn 票据绑定插件_只能一次且过期归还额度并记诊断() {
    let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
    let state = &fixture.state;
    let server = HttpAudio::start(audio("mp3").await, StatusCode::OK, HeaderMap::new()).await;
    fixture.mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::ZERO),
    );
    let response = state
        .playback
        .prepare(
            request(
                Quality::K320,
                DeliveryPreference::Auto,
                PlaybackPurpose::Stream,
                true,
            ),
            Some("service"),
            context(Method::GET, HeaderMap::new()),
        )
        .await
        .unwrap();
    assert!(
        state
            .playback
            .consume_ticket(&response.ticket, Some("other"), None)
            .is_none()
    );
    assert!(
        state
            .playback
            .consume_ticket(&response.ticket, Some("service"), None)
            .is_some()
    );
    assert!(
        state
            .playback
            .consume_ticket(&response.ticket, Some("service"), None)
            .is_none()
    );
    let response = state
        .playback
        .prepare(
            request(
                Quality::K320,
                DeliveryPreference::Auto,
                PlaybackPurpose::Stream,
                true,
            ),
            Some("service"),
            context(Method::GET, HeaderMap::new()),
        )
        .await
        .unwrap();
    state.playback.0.tickets.expire_now(&response.ticket);
    state.playback.expire_tickets().await;
    assert!(
        state
            .playback
            .consume_ticket(&response.ticket, Some("service"), None)
            .is_none()
    );
    let (logs, _) = state
        .db
        .playback_logs(Some(1), 50, 0, now_ms())
        .await
        .unwrap();
    assert_eq!(logs[0].outcome.as_deref(), Some("expired"));
    assert!(
        state
            .db
            .playback_log_detail(logs[0].id, Some(1), now_ms())
            .await
            .unwrap()
            .unwrap()
            .1
            .iter()
            .any(|e| e.stage == "ticket_expired")
    );
    state.playback.shutdown().await;
    state.sources.shutdown().await;
    server.close().await;
}

#[tokio::test]
async fn 无声明音源与解码器部署故障返回不同_reason() {
    let fixture = make_fixture(&[]).await;
    let state = &fixture.state;
    let error = state
        .playback
        .prepare(
            request(
                Quality::K320,
                DeliveryPreference::Auto,
                PlaybackPurpose::Stream,
                false,
            ),
            Some("service"),
            context(Method::GET, HeaderMap::new()),
        )
        .await
        .unwrap_err();
    assert_eq!(error.0.reason.as_deref(), Some("no_source"));
    assert_eq!(error.status(), StatusCode::BAD_GATEWAY);
    let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
    let state = &fixture.state;
    fixture.mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::url("http://127.0.0.1:9/audio", Duration::ZERO),
    );
    let service = service_with(
        state,
        state.catalog.clone(),
        AudioProbe::new(state.outbound.clone())
            .with_program(fixture._dir.path().join("missing-ffmpeg")),
    );
    let error = service
        .prepare(
            request(
                Quality::K320,
                DeliveryPreference::Auto,
                PlaybackPurpose::Stream,
                false,
            ),
            Some("service"),
            context(Method::GET, HeaderMap::new()),
        )
        .await
        .unwrap_err();
    assert_eq!(error.0.reason.as_deref(), Some("decoder_unavailable"));
    let instance = &state.sources.list().unwrap()[0].instances[0];
    let logs = DownloadLogs::default();
    let error = service
        .test_source(1, &instance.id, "tr-wy-a", Some(Quality::K320))
        .with_subscriber(logs.dispatch())
        .await
        .err()
        .unwrap();
    assert_source_test_failure(
        &error,
        &logs,
        &instance.id,
        "宿主音频解码器不可用，请检查 FFmpeg 部署",
        "decoder_unavailable",
        "decoder_unavailable",
    );
    assert!(
        state
            .sources
            .schedule(&instance.id)
            .unwrap()
            .iter()
            .all(|s| s.failed == 0)
    );
    service.shutdown().await;
    state.sources.shutdown().await;
}

#[tokio::test]
async fn 音频跳转与代理字节及_head_和下载非零范围拒绝() {
    let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
    let state = &fixture.state;
    let bytes = audio("mp3").await;
    let server = HttpAudio::start(bytes.clone(), StatusCode::OK, HeaderMap::new()).await;
    fixture.mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::ZERO),
    );
    let client = context(Method::GET, HeaderMap::new());
    let stream = request(
        Quality::K320,
        DeliveryPreference::Auto,
        PlaybackPurpose::Stream,
        true,
    );
    // 跳转前校验失败，仍应保留已选定的交付方式，并记录具体的失败阶段。
    let mismatched = state
        .playback
        .prepare(stream.clone(), None, client.clone())
        .await
        .unwrap();
    assert_eq!(mismatched.media.delivery, MediaDelivery::Redirect);
    let head = context(Method::HEAD, HeaderMap::new());
    let rejected = media::deliver_web_audio(state, &mismatched.ticket, 1, &head, None).await;
    assert_eq!(rejected.status(), StatusCode::BAD_GATEWAY);
    let (logs, _) = state
        .db
        .playback_logs(Some(1), 1, 0, now_ms())
        .await
        .unwrap();
    let (log, events) = state
        .db
        .playback_log_detail(logs[0].id, Some(1), now_ms())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(log.outcome.as_deref(), Some("failed"));
    assert_eq!(log.delivery.as_deref(), Some("redirect"));
    assert!(
        events
            .iter()
            .any(|e| e.stage == "ticket" && e.error.as_deref() == Some("request_mismatch"))
    );
    assert!(!events.iter().any(|e| e.stage == "redirect"));
    let prepared = state
        .playback
        .prepare(stream, None, client.clone())
        .await
        .unwrap();
    let response = media::deliver_web_audio(state, &prepared.ticket, 1, &client, None).await;
    assert_eq!(response.status(), StatusCode::FOUND);
    assert_eq!(response.headers()[header::LOCATION], server.url);
    let proxy = request(
        Quality::K320,
        DeliveryPreference::Proxy,
        PlaybackPurpose::Stream,
        true,
    );
    // 已拿到上游响应头，但客户端在读取数据前取消。
    let cancelled = state
        .playback
        .prepare(proxy.clone(), None, client.clone())
        .await
        .unwrap();
    drop(media::deliver_web_audio(state, &cancelled.ticket, 1, &client, None).await);
    let prepared = state
        .playback
        .prepare(proxy, None, client.clone())
        .await
        .unwrap();
    let response = media::deliver_web_audio(
        state,
        &prepared.ticket,
        1,
        &client,
        Some(HeaderValue::from_static("attachment; filename=test.mp3")),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_DISPOSITION],
        "attachment; filename=test.mp3"
    );
    assert_eq!(
        axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .as_ref(),
        bytes
    );
    let client = context(Method::HEAD, HeaderMap::new());
    let prepared = state
        .playback
        .prepare(
            request(
                Quality::K320,
                DeliveryPreference::Auto,
                PlaybackPurpose::Stream,
                true,
            ),
            None,
            client.clone(),
        )
        .await
        .unwrap();
    let response = media::deliver_web_audio(state, &prepared.ticket, 1, &client, None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_LENGTH],
        bytes.len().to_string()
    );
    assert!(
        axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .is_empty()
    );
    let mut headers = HeaderMap::new();
    headers.insert(header::RANGE, HeaderValue::from_static("bytes=100-"));
    for delivery in [DeliveryPreference::Auto, DeliveryPreference::Proxy] {
        let error = state
            .playback
            .prepare(
                request(Quality::K320, delivery, PlaybackPurpose::Download, true),
                None,
                context(Method::GET, headers.clone()),
            )
            .await
            .unwrap_err();
        assert_eq!(error.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    }
    state.playback.shutdown().await;
    let (logs, _) = state
        .db
        .playback_logs(Some(1), 50, 0, now_ms())
        .await
        .unwrap();
    let mut copies = 0;
    for log in logs {
        let (_, events) = state
            .db
            .playback_log_detail(log.id, Some(1), now_ms())
            .await
            .unwrap()
            .unwrap();
        let stages: Vec<_> = events
            .iter()
            .map(|event| event.stage.as_str())
            .filter(|stage| stage.starts_with("proxy_"))
            .collect();
        if log.outcome.as_deref() == Some("success") && stages.contains(&"proxy_copy") {
            copies += 1;
            assert_eq!(
                stages,
                ["proxy_response", "proxy_first_frame", "proxy_copy"]
            );
        } else {
            assert!(!stages.contains(&"proxy_first_frame"));
        }
    }
    assert_eq!(copies, 1);
    state.sources.shutdown().await;
    server.close().await;
}

fn instance_id(state: &AppState, plugin: &str) -> String {
    state
        .sources
        .list()
        .unwrap()
        .into_iter()
        .find(|p| p.id == plugin)
        .unwrap()
        .instances
        .remove(0)
        .id
}
async fn dispatch(state: &AppState, plugin: &str, value: serde_json::Value) {
    state
        .sources
        .update(
            &instance_id(state, plugin),
            serde_json::from_value(value).unwrap(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn 全部主力一起竞速且旧客户端提交的层级不再分批() {
    let fixture = make_fixture(&[
        ("first", SourceRole::Normal),
        ("second", SourceRole::Normal),
        ("third", SourceRole::Normal),
    ])
    .await;
    let state = &fixture.state;
    dispatch(
        state,
        "third",
        serde_json::json!({"role":"normal","tier":2}),
    )
    .await;
    let server = HttpAudio::start(audio("mp3").await, StatusCode::OK, HeaderMap::new()).await;
    // 首发的一个很快失败，另一个仍在途：第三个应立即补位，而不是等第二个也结束。
    fixture.mock.plan(
        "first",
        "a",
        Quality::K320,
        Plan {
            result: Err(crate::sources::SourceError::new(
                ErrorCode::NotFound,
                "离线测试错误",
            )),
            delay: Duration::from_millis(50),
        },
    );
    fixture.mock.plan(
        "second",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::from_secs(3)),
    );
    fixture.mock.plan(
        "third",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::ZERO),
    );
    state
        .settings
        .update(
            serde_json::json!({"urlCacheTTL":0,"sourceConcurrency":3,"sourceSelection":"speed"})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await
        .unwrap();
    let started = Instant::now();
    let response = state
        .playback
        .prepare(
            request(
                Quality::K320,
                DeliveryPreference::Auto,
                PlaybackPurpose::Stream,
                true,
            ),
            Some("service"),
            context(Method::GET, HeaderMap::new()),
        )
        .await
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    let ticket = state
        .playback
        .consume_ticket(&response.ticket, Some("service"), None)
        .unwrap();
    assert_eq!(ticket.selected.candidate.plugin_id, "third");
    let calls: Vec<_> = fixture
        .mock
        .calls()
        .into_iter()
        .map(|(p, _, _)| p)
        .collect();
    assert_eq!(calls, ["first", "second", "third"]);
    let (logs, _) = state
        .db
        .playback_logs(Some(1), 50, 0, now_ms())
        .await
        .unwrap();
    let events = state
        .db
        .playback_log_detail(logs[0].id, Some(1), now_ms())
        .await
        .unwrap()
        .unwrap()
        .1;
    assert!(events.iter().all(|event| event.stage != "tier_advance"));
    state.playback.shutdown().await;
    state.sources.shutdown().await;
    server.close().await;
}

#[tokio::test]
async fn 调度预览与真实竞速的启动顺序和时间一致() {
    let names = ["good-a", "good-b", "weak", "limited", "good-c", "good-d"];
    let fixture = make_fixture(&names.map(|name| (name, SourceRole::Normal))).await;
    let state = &fixture.state;
    state
        .settings
        .update(
            serde_json::json!({"urlCacheTTL":0,"sourceConcurrency":4,"sourceSelection":"speed"})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await
        .unwrap();
    // 评分让 good-d 领先；weak 降级、limited 正在限流。
    let now = now_ms();
    crate::sources::tests::restore_schedule(
        &state.sources,
        &source_candidate(state, "good-d"),
        serde_json::json!([{
            "platform":"wy","action":"musicUrl","consecutive":0,"lastFail":0,"cooldown":0,"retryUntil":0,
            "samples":vec![serde_json::json!({"at":now,"weight":1.0,"ms":350}); 4]
        }]),
    );
    crate::sources::tests::restore_schedule(
        &state.sources,
        &source_candidate(state, "weak"),
        serde_json::json!([{
            "platform":"wy","action":"musicUrl","consecutive":3,"lastFail":now,"cooldown":now+30_000,"retryUntil":0,
            "samples":vec![serde_json::json!({"at":now,"weight":-1.0,"ms":-1}); 3]
        }]),
    );
    state
        .sources
        .backoff_media(&source_candidate(state, "limited"), "wy", 60_000);
    for name in names {
        fixture.mock.plan(
            name,
            "a",
            Quality::K320,
            Plan {
                result: Err(crate::sources::SourceError::new(
                    ErrorCode::NotFound,
                    "离线测试错误",
                )),
                delay: Duration::from_millis(1500),
            },
        );
    }
    let plan = state.playback.dispatch_plan("wy", Some(Quality::K320));
    let order: Vec<_> = plan.normal.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(order, ["good-d", "good-a", "good-b", "good-c", "weak"]);
    // 有实例正在限流，缩减为每批一个，未积累首波数据时使用冷启动等待。
    assert_eq!(plan.hedge_ms, 250);
    assert_eq!(
        plan.normal.iter().map(|s| s.start_ms).collect::<Vec<_>>(),
        [Some(0), Some(250), Some(500), Some(750), None]
    );
    assert_eq!(plan.normal[0].success_rate, Some(1.0));
    assert_eq!(plan.normal[0].typical_ms, Some(350));
    assert_eq!(plan.normal[4].state, plan::SourceState::Degraded);
    assert_eq!(plan.normal[4].success_rate, Some(0.0));
    assert_eq!(plan.paused.len(), 1);
    assert_eq!(plan.paused[0].name, "limited");
    assert_eq!(plan.paused[0].state, plan::SourceState::Backoff);
    assert!(plan.paused[0].until.is_some_and(|until| until > now));

    let events = TraceEvents::default();
    assert!(
        state
            .playback
            .resolve(
                track("wy", "a"),
                Quality::K320,
                Options {
                    selection: crate::settings::SourceSelection::Speed,
                    ..attempt_options(state, 4)
                },
                events.clone(),
            )
            .await
            .is_err()
    );
    // 每个音源首次取链的先后与时间；后续降档重试不属于启动顺序。
    let mut starts: Vec<(String, i64)> = Vec::new();
    for event in events.snapshot() {
        let id = event.instance_id.unwrap_or_default();
        if event.stage == "music_url_start" && starts.iter().all(|(known, _)| *known != id) {
            starts.push((id, event.at));
        }
    }
    assert_eq!(
        starts.iter().map(|(id, _)| id).collect::<Vec<_>>(),
        plan.normal
            .iter()
            .map(|source| &source.instance_id)
            .collect::<Vec<_>>()
    );
    for ((_, at), source) in starts.iter().zip(&plan.normal) {
        let offset = at - starts[0].1;
        // 预览给不出启动时间的只能等前面的失败后补位。
        match source.start_ms {
            Some(start) => assert!(
                (start as i64 - 20..start as i64 + 300).contains(&offset),
                "{} 预览 {start}，实际 {offset}",
                source.name
            ),
            None => assert!(offset >= 1400, "{} 实际 {offset}", source.name),
        }
    }
    state.playback.shutdown().await;
    state.sources.shutdown().await;
}

#[tokio::test]
async fn 兜底音源可提为主力且普通音源降为兜底后按创建顺序调用() {
    let fixture = make_fixture(&[
        ("normal", SourceRole::Normal),
        ("backup-a", SourceRole::Fallback),
        ("backup-b", SourceRole::Fallback),
    ])
    .await;
    let state = &fixture.state;
    let server = HttpAudio::start(audio("mp3").await, StatusCode::OK, HeaderMap::new()).await;
    state
        .settings
        .update(
            serde_json::json!({"urlCacheTTL":0})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await
        .unwrap();
    let prepare = move || async move {
        let response = state
            .playback
            .prepare(
                request(
                    Quality::K320,
                    DeliveryPreference::Auto,
                    PlaybackPurpose::Stream,
                    false,
                ),
                Some("service"),
                context(Method::GET, HeaderMap::new()),
            )
            .await
            .unwrap();
        state
            .playback
            .consume_ticket(&response.ticket, Some("service"), None)
            .unwrap()
            .selected
            .candidate
    };

    // 兜底提为主力：在本平台主力阶段与普通音源一起竞速，并按 normal 评分。
    dispatch(state, "backup-a", serde_json::json!({"role":"normal"})).await;
    fixture.mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::error(ErrorCode::NotFound),
    );
    fixture.mock.plan(
        "backup-a",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::ZERO),
    );
    let selected = prepare().await;
    assert_eq!(
        (selected.plugin_id.as_str(), selected.role),
        ("backup-a", SourceRole::Normal)
    );
    assert!(
        fixture
            .mock
            .calls()
            .iter()
            .all(|(plugin, _, _)| plugin != "backup-b")
    );
    assert!(
        !state
            .sources
            .schedule(&instance_id(state, "backup-a"))
            .unwrap()
            .is_empty()
    );

    // 全部改为兜底：按创建顺序 normal → backup-a → backup-b 逐个尝试。
    for plugin in ["backup-a", "normal"] {
        dispatch(state, plugin, serde_json::json!({"role":"fallback"})).await;
    }
    for plugin in ["normal", "backup-a"] {
        fixture
            .mock
            .plan(plugin, "a", Quality::K320, Plan::error(ErrorCode::NotFound));
    }
    fixture.mock.plan(
        "backup-b",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::ZERO),
    );
    let before = fixture.mock.calls().len();
    let selected = prepare().await;
    assert_eq!(
        (selected.plugin_id.as_str(), selected.role),
        ("backup-b", SourceRole::Fallback)
    );
    let mut calls: Vec<_> = fixture.mock.calls()[before..]
        .iter()
        .map(|(plugin, _, _)| plugin.clone())
        .collect();
    // 每个兜底先试完自己的音质链，再轮到下一个。
    calls.dedup();
    assert_eq!(calls, ["normal", "backup-a", "backup-b"]);
    state.playback.shutdown().await;
    state.sources.shutdown().await;
    server.close().await;
}

#[tokio::test]
async fn probe_url_singleflight_survives_cancelled_waiter() {
    use crate::{
        settings::{SourceSelection, StreamMode},
        sources::Candidate,
    };
    use axum::{Router, body::Body, response::Response, routing::get};
    use std::sync::atomic::AtomicUsize;
    use tokio::net::TcpListener;

    let fixture = make_fixture(&[("probe", SourceRole::Normal)]).await;
    private_network(&fixture.state.settings).await;
    let bytes = audio("wav").await;
    let requests = Arc::new(AtomicUsize::new(0));
    let count = requests.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route(
                "/audio",
                get(move || {
                    let bytes = bytes.clone();
                    let count = count.clone();
                    async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(80)).await;
                        Response::new(Body::from(bytes))
                    }
                }),
            ),
        )
        .await
        .unwrap();
    });
    let url = format!("http://{address}/audio");
    let mut track = track("wy", "a");
    track.id = Some(track.host_id());
    let candidate = Candidate {
        id: "src-probe".into(),
        plugin_id: "probe".into(),
        name: "probe".into(),
        fingerprint: "source-fingerprint".into(),
        role: SourceRole::Normal,
        health: crate::sources::HealthTier::Healthy,
        score: 0.0,
        recent: Default::default(),
        capabilities: vec![],
        created_at: 1,
    };
    let playback = fixture.state.playback.clone();
    let options = Options {
        fingerprint: playback.fingerprint(),
        mode: StreamMode::Proxy,
        selection: SourceSelection::Quality,
        concurrency: 2,
        ttl: 60_000,
        preference: DeliveryPreference::Proxy,
        secure: false,
        head: false,
        prefetch: false,
        normal_limit: NORMAL_LIMIT,
        gate: Arc::new(tokio::sync::Semaphore::new(2)),
    };
    let events = TraceEvents::default();
    let first_playback = playback.clone();
    let first_candidate = candidate.clone();
    let first_track = track.clone();
    let first_options = options.clone();
    let first_events = events.clone();
    let first_url = url.clone();
    let first = tokio::spawn(async move {
        first_playback
            .probe_url(
                &first_url,
                &first_candidate,
                &first_track,
                Quality::K320,
                &first_options,
                &first_events,
                false,
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(10)).await;
    let second = tokio::spawn(async move {
        playback
            .probe_url(
                &url,
                &candidate,
                &track,
                Quality::K320,
                &options,
                &events,
                false,
            )
            .await
    });
    first.abort();
    let result = tokio::time::timeout(Duration::from_secs(3), second)
        .await
        .unwrap()
        .unwrap();
    assert!(
        result.is_ok(),
        "second waiter should receive probe result: {result:?}"
    );
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    server.abort();
    fixture.state.playback.shutdown().await;
    fixture.state.sources.shutdown().await;
}

#[tokio::test]
async fn 音质等待窗口内不增发对冲且返回时取消高档请求() {
    let fixture = make_fixture(&[
        ("high", SourceRole::Normal),
        ("low", SourceRole::Normal),
        ("third", SourceRole::Normal),
        ("fourth", SourceRole::Normal),
    ])
    .await;
    let state = &fixture.state;
    fixture.mock.capabilities("high", &["wy"], &[Quality::Flac]);
    fixture.mock.capabilities("low", &["wy"], &[Quality::K320]);
    for plugin in ["third", "fourth"] {
        fixture.mock.capabilities(plugin, &["wy"], &[Quality::K128]);
    }
    for plugin in ["high", "low", "third", "fourth"] {
        fixture.mock.restart(plugin);
    }
    state.sources.ensure_ready().await;
    state
        .settings
        .update(
            serde_json::json!({"urlCacheTTL":0,"sourceConcurrency":4,"sourceSelection":"quality"})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await
        .unwrap();
    let server = HttpAudio::start(audio("wav").await, StatusCode::OK, HeaderMap::new()).await;
    fixture.mock.plan(
        "high",
        "a",
        Quality::Flac,
        Plan::url(&server.url, Duration::from_millis(2500)),
    );
    fixture.mock.plan(
        "low",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::from_millis(20)),
    );
    let response = state
        .playback
        .prepare(
            request(
                Quality::Flac,
                DeliveryPreference::Proxy,
                PlaybackPurpose::Stream,
                false,
            ),
            Some("service"),
            context(Method::GET, HeaderMap::new()),
        )
        .await
        .unwrap();
    assert_eq!(response.media.quality, Quality::K320);
    assert_eq!(fixture.mock.calls().len(), 2);
    assert_eq!(fixture.mock.in_flight.load(Ordering::Acquire), 0);
    assert!(
        state
            .sources
            .schedule(&instance_id(state, "high"))
            .unwrap()
            .is_empty()
    );
    state.playback.shutdown().await;
    state.sources.shutdown().await;
    server.close().await;
}

#[tokio::test]
async fn 半开取消释放占用失败升档且本机探测故障不处罚() {
    let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
    let state = &fixture.state;
    let candidate = source_candidate(state, "normal");
    let now = now_ms();
    crate::sources::tests::restore_schedule(
        &state.sources,
        &candidate,
        serde_json::json!([{
            "platform":"wy","action":"musicUrl","samples":[{"at":now,"weight":-1.0,"ms":-1}],
            "consecutive":4,"lastFail":now,"cooldown":now,"retryUntil":now-1,"quarantineSteps":1
        }]),
    );
    fixture.mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::url("https://media.invalid/cancel", Duration::from_secs(2)),
    );
    let playback = state.playback.clone();
    let lane = selection::Lane {
        candidate: candidate.clone(),
        track: track("wy", "a"),
        qualities: VecDeque::new(),
        original: Quality::K320,
    };
    let options = attempt_options(state, 1);
    let cloned_lane = lane.clone();
    let cloned_options = options.clone();
    let cancelled = tokio::spawn(async move {
        let _ = playback
            .attempt(
                &cloned_lane,
                Quality::K320,
                &cloned_options,
                "cancel",
                &TraceEvents::default(),
            )
            .await;
    });
    tokio::time::timeout(Duration::from_secs(1), async {
        while fixture.mock.calls().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!state.sources.can_call(&candidate, "wy"));
    cancelled.abort();
    assert!(cancelled.await.unwrap_err().is_cancelled());
    assert!(state.sources.can_call(&candidate, "wy"));
    let before = state.sources.schedule(&candidate.id).unwrap().remove(0);
    assert_eq!((before.failed, before.consecutive_failures), (1, 4));
    let url = "https://media.invalid/local-fault";
    fixture
        .mock
        .plan("normal", "a", Quality::K320, Plan::url(url, Duration::ZERO));
    for error in [
        crate::media::probe::ProbeError::Busy,
        crate::media::probe::ProbeError::DecoderUnavailable,
    ] {
        let key = format!(
            "{}:{}:{}:{}:{}:{}:false",
            options.fingerprint,
            candidate.id,
            candidate.fingerprint,
            lane.track.duration_ms,
            Quality::K320.as_str(),
            url
        );
        state
            .playback
            .0
            .caches
            .lock()
            .unwrap()
            .probes
            .insert(key, (now_ms() + 1000, Err(error)));
        assert!(
            state
                .playback
                .attempt(
                    &lane,
                    Quality::K320,
                    &options,
                    "local-fault",
                    &TraceEvents::default()
                )
                .await
                .is_err()
        );
        assert!(state.sources.can_call(&candidate, "wy"));
        assert_eq!(state.sources.schedule(&candidate.id).unwrap()[0].failed, 1);
    }
    // 半开取链缺歌亦未恢复可播放，必须立即下一档，不能被 FAIL_GRACE 吞掉。
    fixture.mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::error(ErrorCode::NotFound),
    );
    let started = now_ms();
    assert!(
        state
            .playback
            .attempt(
                &lane,
                Quality::K320,
                &options,
                "half-failure",
                &TraceEvents::default()
            )
            .await
            .is_err()
    );
    let failed = state.sources.schedule(&candidate.id).unwrap().remove(0);
    assert_eq!((failed.failed, failed.consecutive_failures), (2, 5));
    assert!(failed.retry_until >= started + 15 * 60 * 1000);
    assert!(!state.sources.can_call(&candidate, "wy"));
    state.playback.shutdown().await;
    state.sources.shutdown().await;
}

fn attempt_options(state: &AppState, concurrency: usize) -> Options {
    Options {
        fingerprint: state.playback.fingerprint(),
        mode: crate::settings::StreamMode::Proxy,
        selection: crate::settings::SourceSelection::Speed,
        concurrency,
        ttl: 0,
        preference: DeliveryPreference::Proxy,
        secure: false,
        head: false,
        prefetch: false,
        normal_limit: NORMAL_LIMIT,
        gate: Arc::new(tokio::sync::Semaphore::new(concurrency)),
    }
}
fn source_candidate(state: &AppState, plugin: &str) -> crate::sources::Candidate {
    state
        .sources
        .candidates(
            "wy",
            lxsc_proto::source::SourceAction::MusicUrl,
            SourceRole::Normal,
        )
        .into_iter()
        .find(|candidate| candidate.plugin_id == plugin)
        .unwrap()
}

#[tokio::test]
async fn 五毫秒假链的非音频与超时均持续降分四批失败隔离() {
    for timeout in [false, true] {
        let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
        let state = &fixture.state;
        let candidate = source_candidate(state, "normal");
        let server = if timeout {
            None
        } else {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html"));
            Some(HttpAudio::start(b"not audio".to_vec(), StatusCode::OK, headers).await)
        };
        let held = if timeout {
            Some(transmission_server(Vec::new(), "probe-timeout").await)
        } else {
            None
        };
        let url = server.as_ref().map_or_else(
            || held.as_ref().unwrap().url.as_str(),
            |server| server.url.as_str(),
        );
        fixture.mock.plan(
            "normal",
            "a",
            Quality::K320,
            Plan::url(url, Duration::from_millis(5)),
        );
        let lane = selection::Lane {
            candidate: candidate.clone(),
            track: track("wy", "a"),
            qualities: VecDeque::new(),
            original: Quality::K320,
        };
        let options = attempt_options(state, 1);
        let mut previous = 0.0;
        for n in 1..=4 {
            if n > 1 {
                crate::sources::tests::separate_failure_batch(&state.sources, &candidate.id);
            }
            let events = TraceEvents::default();
            assert!(
                state
                    .playback
                    .attempt(&lane, Quality::K320, &options, "fake-link", &events)
                    .await
                    .is_err()
            );
            assert!(
                events
                    .snapshot()
                    .iter()
                    .any(|event| event.stage == "media_probe"
                        && event.error.as_deref()
                            == Some(if timeout { "timeout" } else { "non_audio" }))
            );
            let status = state.sources.schedule(&candidate.id).unwrap().remove(0);
            assert_eq!(status.action, "musicUrl");
            assert_eq!(
                (status.success, status.failed, status.consecutive_failures),
                (0, n as usize, n)
            );
            assert!(status.score < previous, "假链不能刷高分");
            previous = status.score;
            if n == 2 {
                assert!(status.cooling_until > now_ms());
            }
            if n == 4 {
                assert!(status.retry_until > now_ms());
            }
        }
        assert!(!state.sources.can_call(&candidate, "wy"));
        assert!(state.sources.can_call(&candidate, "tx"));
        assert_eq!(fixture.mock.calls().len(), 4);
        let stats = state.sources.call_statistics(&candidate.id, 1).unwrap();
        assert_eq!((stats.total.calls, stats.total.success), (4, 4));
        state.playback.shutdown().await;
        state.sources.shutdown().await;
    }
}

#[tokio::test]
async fn 新链网络私网坏音频和上游状态全记失败而缓存探测不罚源() {
    let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
    let state = &fixture.state;
    let candidate = source_candidate(state, "normal");
    for mode in [
        "invalid_audio",
        "incomplete_audio",
        "expired",
        "upstream_status",
        "network",
        "private_address",
    ] {
        state.sources.reset_schedule(&candidate.id).await.unwrap();
        state.playback.0.caches.lock().unwrap().clear();
        let status = match mode {
            "expired" => StatusCode::GONE,
            "upstream_status" => StatusCode::BAD_GATEWAY,
            _ => StatusCode::OK,
        };
        let bytes = if mode == "incomplete_audio" {
            audio("wav").await
        } else {
            b"not audio".to_vec()
        };
        let server = HttpAudio::start(bytes, status, HeaderMap::new()).await;
        let mut song = track("wy", "a");
        if mode == "incomplete_audio" {
            song.duration_ms = 180_000;
        }
        let unused = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let unavailable = format!("http://{}/audio", unused.local_addr().unwrap());
        drop(unused);
        if mode == "private_address" {
            state
                .settings
                .update(
                    serde_json::json!({"networkAllowPrivate":false})
                        .as_object()
                        .unwrap()
                        .clone(),
                )
                .await
                .unwrap();
        }
        let url = if mode == "network" {
            unavailable.as_str()
        } else {
            server.url.as_str()
        };
        fixture.mock.plan(
            "normal",
            "a",
            Quality::K320,
            Plan::url(url, Duration::from_millis(5)),
        );
        let lane = selection::Lane {
            candidate: candidate.clone(),
            track: song.clone(),
            qualities: VecDeque::new(),
            original: Quality::K320,
        };
        let options = attempt_options(state, 1);
        let events = TraceEvents::default();
        assert!(
            state
                .playback
                .attempt(&lane, Quality::K320, &options, mode, &events)
                .await
                .is_err()
        );
        let probe_category = if mode == "network" { "upstream" } else { mode };
        assert!(
            events
                .snapshot()
                .iter()
                .any(|event| event.stage == "media_probe"
                    && event.error.as_deref() == Some(probe_category)),
            "{mode}"
        );
        let before = state.sources.schedule(&candidate.id).unwrap().remove(0);
        assert_eq!((before.success, before.failed), (0, 1));
        assert!(before.score < 0.0);
        assert!(
            state
                .playback
                .probe_url(
                    url,
                    &candidate,
                    &song,
                    Quality::K320,
                    &options,
                    &events,
                    true,
                )
                .await
                .is_err()
        );
        assert_eq!(state.sources.schedule(&candidate.id).unwrap()[0].failed, 1);
        private_network(&state.settings).await;
        server.close().await;
    }
    state.playback.shutdown().await;
    state.sources.shutdown().await;
}

#[tokio::test]
async fn 端到端成功只记一次总延迟与降档权重且本机忙不罚源() {
    let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
    let state = &fixture.state;
    let candidate = source_candidate(state, "normal");
    let server = HttpAudio::start(audio("wav").await, StatusCode::OK, HeaderMap::new()).await;
    fixture.mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::from_millis(80)),
    );
    let lane = selection::Lane {
        candidate: candidate.clone(),
        track: track("wy", "a"),
        qualities: VecDeque::new(),
        original: Quality::Flac,
    };
    let options = attempt_options(state, 1);
    assert!(
        state
            .playback
            .attempt(
                &lane,
                Quality::K320,
                &options,
                "downgrade",
                &TraceEvents::default()
            )
            .await
            .is_ok()
    );
    let status = state.sources.schedule(&candidate.id).unwrap().remove(0);
    assert_eq!(
        (
            status.action.as_str(),
            status.samples,
            status.success,
            status.failed
        ),
        ("musicUrl", 1, 1, 0)
    );
    assert!(status.p50_ms >= 80);
    assert!(
        (status.score - (0.85 - (status.p50_ms as f64 / 10_000.0).min(0.35)) / 2.0).abs() < 0.001
    );
    state.sources.reset_schedule(&candidate.id).await.unwrap();
    let url = "https://media.invalid/busy";
    fixture
        .mock
        .plan("normal", "a", Quality::K320, Plan::url(url, Duration::ZERO));
    let key = format!(
        "{}:{}:{}:{}:{}:{}:false",
        options.fingerprint,
        candidate.id,
        candidate.fingerprint,
        lane.track.duration_ms,
        Quality::K320.as_str(),
        url
    );
    state.playback.0.caches.lock().unwrap().probes.insert(
        key,
        (now_ms() + 1000, Err(crate::media::probe::ProbeError::Busy)),
    );
    assert!(
        state
            .playback
            .attempt(
                &lane,
                Quality::K320,
                &options,
                "busy",
                &TraceEvents::default()
            )
            .await
            .is_err()
    );
    assert!(state.sources.schedule(&candidate.id).unwrap().is_empty());
    state.playback.shutdown().await;
    state.sources.shutdown().await;
    server.close().await;
}

#[tokio::test]
async fn 半开完整播放同一实例平台仅单次在途且成功立即恢复() {
    let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
    let state = &fixture.state;
    let candidate = source_candidate(state, "normal");
    let now = now_ms();
    crate::sources::tests::restore_schedule(
        &state.sources,
        &candidate,
        serde_json::json!([{
            "platform":"wy","action":"musicUrl","samples":vec![serde_json::json!({"at":now,"weight":-1.0,"ms":-1}); 4],
            "consecutive":4,"lastFail":now,"cooldown":now,"retryUntil":now-1,"silent":2
        }]),
    );
    let server = HttpAudio::start(audio("wav").await, StatusCode::OK, HeaderMap::new()).await;
    fixture.mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::from_millis(100)),
    );
    assert_eq!(
        source_candidate(state, "normal").health,
        crate::sources::HealthTier::HalfOpen
    );
    let lane = selection::Lane {
        candidate: candidate.clone(),
        track: track("wy", "a"),
        qualities: VecDeque::new(),
        original: Quality::K320,
    };
    let options = attempt_options(state, 2);
    let events = TraceEvents::default();
    let (first, second) = tokio::join!(
        state
            .playback
            .attempt(&lane, Quality::K320, &options, "half-open-a", &events),
        state
            .playback
            .attempt(&lane, Quality::K320, &options, "half-open-b", &events),
    );
    assert!(first.is_ok());
    assert!(second.is_err());
    assert_eq!(fixture.mock.calls().len(), 1);
    let status = state.sources.schedule(&candidate.id).unwrap().remove(0);
    assert_eq!(
        (
            status.consecutive_failures,
            status.cooling_until,
            status.retry_until
        ),
        (0, 0, 0)
    );
    assert_eq!(
        source_candidate(state, "normal").health,
        crate::sources::HealthTier::Healthy
    );
    state.playback.shutdown().await;
    state.sources.shutdown().await;
    server.close().await;
}

#[tokio::test]
async fn 三路取链占满时替换慢源且取消不进入失败样本() {
    let fixture =
        make_fixture(&["first", "second", "third", "fourth"].map(|id| (id, SourceRole::Normal)))
            .await;
    let state = &fixture.state;
    let server = HttpAudio::start(audio("wav").await, StatusCode::OK, HeaderMap::new()).await;
    for id in ["first", "second", "third", "fourth"] {
        let ms = if id == "fourth" { 5 } else { 3000 };
        fixture.mock.plan(
            id,
            "a",
            Quality::K320,
            Plan::url(&server.url, Duration::from_millis(ms)),
        );
    }
    let plan = state.playback.dispatch_plan("wy", Some(Quality::K320));
    assert_eq!(
        plan.normal.iter().map(|i| i.start_ms).collect::<Vec<_>>(),
        [Some(0), Some(0), Some(250), Some(500)]
    );
    let events = TraceEvents::default();
    let options = attempt_options(state, 3);
    let started = Instant::now();
    let selected = state
        .playback
        .resolve(
            track("wy", "a"),
            Quality::K320,
            options.clone(),
            events.clone(),
        )
        .await
        .unwrap();
    assert_eq!(selected.candidate.plugin_id, "fourth");
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(fixture.mock.maximum.load(Ordering::Acquire), 3);
    assert_eq!(fixture.mock.in_flight.load(Ordering::Acquire), 0);
    assert_eq!(options.gate.available_permits(), 3);
    let log = events.snapshot();
    let swaps: Vec<_> = log
        .iter()
        .filter(|e| e.stage == "source_replaced")
        .collect();
    assert_eq!(swaps.len(), 1);
    assert!(swaps[0].elapsed_ms.unwrap() >= 500);
    for name in ["first", "second", "third"] {
        let source = source_candidate(state, name);
        assert_eq!(source.recent.active, 0);
        assert!(source.recent.ewma_ms > 0);
        assert!(state.sources.schedule(&source.id).unwrap().is_empty());
    }
    state.playback.shutdown().await;
    state.sources.shutdown().await;
    server.close().await;
}

#[tokio::test]
async fn 多源一起变慢时保留最早在途的一路直到完整成功() {
    let names = ["first", "second", "third", "fourth", "fifth"];
    let fixture = make_fixture(&names.map(|id| (id, SourceRole::Normal))).await;
    let state = &fixture.state;
    let server = HttpAudio::start(audio("wav").await, StatusCode::OK, HeaderMap::new()).await;
    for name in names {
        fixture.mock.plan(
            name,
            "a",
            Quality::K320,
            Plan::url(&server.url, Duration::from_millis(1150)),
        );
    }
    let events = TraceEvents::default();
    let selected = state
        .playback
        .resolve(
            track("wy", "a"),
            Quality::K320,
            attempt_options(state, 2),
            events.clone(),
        )
        .await
        .unwrap();
    assert_eq!(selected.candidate.plugin_id, "second");
    assert!(
        events
            .snapshot()
            .iter()
            .any(|e| e.stage == "source_replaced")
    );
    assert_eq!(fixture.mock.maximum.load(Ordering::Acquire), 2);
    assert_eq!(fixture.mock.in_flight.load(Ordering::Acquire), 0);
    state.playback.shutdown().await;
    state.sources.shutdown().await;
    server.close().await;
}

#[tokio::test]
async fn 替换后其余源失败仍能取回唯一有效的慢源且只重试一次() {
    let fixture =
        make_fixture(&["first", "second", "third"].map(|id| (id, SourceRole::Normal))).await;
    let state = &fixture.state;
    let server = HttpAudio::start(audio("wav").await, StatusCode::OK, HeaderMap::new()).await;
    fixture.mock.plan(
        "first",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::from_millis(850)),
    );
    let mut failure = Plan::error(ErrorCode::Upstream);
    failure.delay = Duration::from_millis(750);
    fixture.mock.plan("second", "a", Quality::K320, failure);
    fixture.mock.plan(
        "third",
        "a",
        Quality::K320,
        Plan::error(ErrorCode::Upstream),
    );
    let selected = state
        .playback
        .resolve(
            track("wy", "a"),
            Quality::K320,
            attempt_options(state, 2),
            TraceEvents::default(),
        )
        .await
        .unwrap();
    assert_eq!(selected.candidate.plugin_id, "first");
    assert_eq!(
        fixture
            .mock
            .calls()
            .iter()
            .map(|c| c.0.as_str())
            .collect::<Vec<_>>(),
        ["first", "second", "third", "first"]
    );
    assert_eq!(fixture.mock.maximum.load(Ordering::Acquire), 2);
    let status = state
        .sources
        .schedule(&selected.candidate.id)
        .unwrap()
        .remove(0);
    assert_eq!((status.samples, status.failed), (1, 0));
    state.playback.shutdown().await;
    state.sources.shutdown().await;
    server.close().await;
}

#[tokio::test]
async fn 稳定时单发且每二十次探索空闲新源预览不消耗次数() {
    let fixture =
        make_fixture(&["fast", "regular", "new"].map(|id| (id, SourceRole::Normal))).await;
    let state = &fixture.state;
    for (id, ms) in [("fast", 90), ("regular", 300)] {
        let source = source_candidate(state, id);
        for _ in 0..8 {
            state.sources.report_media(&source, "wy", true, ms);
        }
    }
    let song = track("wy", "a");
    let lanes = || {
        state.playback.lanes(
            std::slice::from_ref(&song),
            Quality::K320,
            SourceSelection::Speed,
            SourceRole::Normal,
        )
    };
    for _ in 0..19 {
        let mut pending = lanes();
        let policy = state.playback.policy(&mut pending, 3, false, false);
        assert_eq!(policy.initial, 1);
        assert_eq!(pending[0].candidate.name, "fast");
        assert_eq!(pending[1].candidate.name, "regular");
        assert_eq!(policy.delay, Duration::from_millis(150));
    }
    for _ in 0..3 {
        let plan = state.playback.dispatch_plan("wy", Some(Quality::K320));
        assert_eq!(
            plan.normal
                .iter()
                .map(|i| (i.name.as_str(), i.start_ms))
                .collect::<Vec<_>>(),
            [("fast", Some(0)), ("new", Some(0)), ("regular", Some(150))]
        );
    }
    assert!(fixture.mock.calls().is_empty());
    let mut pending = lanes();
    assert_eq!(
        state.playback.policy(&mut pending, 3, false, false).initial,
        2
    );
    assert_eq!(pending[1].candidate.name, "new");
    assert_eq!(
        state.playback.policy(&mut lanes(), 3, false, false).initial,
        1
    );
    let mut unstable = lanes();
    for l in &mut unstable {
        l.candidate.recent.successes = 0;
        l.candidate.recent.samples = 3;
    }
    assert_eq!(
        state.playback.policy(&mut unstable, 3, false, true).initial,
        3
    );
    assert_eq!(
        state.playback.policy(&mut unstable, 2, false, true).initial,
        2
    );
    assert_eq!(
        state.playback.policy(&mut unstable, 3, true, true).initial,
        1
    );
    assert_eq!(
        policy::quality_wait(Quality::K128, &unstable[0]),
        Duration::from_millis(75)
    );
    assert_eq!(
        policy::quality_wait(Quality::Flac, &pending[0]),
        Duration::from_millis(150)
    );
    state.playback.shutdown().await;
    state.sources.shutdown().await;
}

#[tokio::test]
async fn 实际首波更新预览与多源预取等待且不跨平台音质() {
    let fixture =
        make_fixture(&["first", "second", "other"].map(|id| (id, SourceRole::Normal))).await;
    let state = &fixture.state;
    let server = HttpAudio::start(audio("wav").await, StatusCode::OK, HeaderMap::new()).await;
    fixture.mock.plan(
        "first",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::from_millis(5)),
    );
    for id in ["second", "other"] {
        fixture.mock.plan(
            id,
            "a",
            Quality::K320,
            Plan::url(&server.url, Duration::from_secs(3)),
        );
    }
    let song = track("wy", "a");
    let options = attempt_options(state, 3);
    // 放入一个已知耗时，确保实际三次成功后确实越过四次门槛，避免依赖机器解码速度。
    state
        .playback
        .0
        .caches
        .lock()
        .unwrap()
        .waves
        .entry(("wy".into(), Quality::K320))
        .or_default()
        .record(now_ms(), Duration::from_millis(370));
    for _ in 0..3 {
        let result = state
            .playback
            .resolve(
                song.clone(),
                Quality::K320,
                options.clone(),
                TraceEvents::default(),
            )
            .await
            .unwrap();
        assert_eq!(result.candidate.plugin_id, "first");
    }
    let preview = |platform, quality| {
        state
            .playback
            .dispatch_plan(platform, Some(quality))
            .hedge_ms
    };
    assert_eq!(preview("tx", Quality::K320), 250);
    assert_eq!(preview("wy", Quality::Flac), 250);
    let delay = preview("wy", Quality::K320);
    assert!((380..=500).contains(&delay));
    assert_eq!(
        state.playback.prefetch_wait(&song, Quality::K320, 3),
        Duration::from_millis(delay)
    );
    assert_eq!(
        state.playback.prefetch_wait(&song, Quality::K320, 1),
        Duration::from_secs(1)
    );
    state.playback.shutdown().await;
    state.sources.shutdown().await;
    server.close().await;
}

#[tokio::test]
async fn 阶梯对冲首波快命中不调用第三第四而慢或失败自动补位() {
    for mode in ["fast", "slow", "failed"] {
        let fixture = make_fixture(&[
            ("first", SourceRole::Normal),
            ("second", SourceRole::Normal),
            ("third", SourceRole::Normal),
            ("fourth", SourceRole::Normal),
        ])
        .await;
        let state = &fixture.state;
        state.settings.update(serde_json::json!({"urlCacheTTL":0,"sourceConcurrency":4,"sourceSelection":"speed"}).as_object().unwrap().clone()).await.unwrap();
        let server = HttpAudio::start(audio("wav").await, StatusCode::OK, HeaderMap::new()).await;
        fixture.mock.plan(
            "first",
            "a",
            Quality::K320,
            if mode == "failed" {
                Plan {
                    result: Err(crate::sources::SourceError::new(
                        ErrorCode::Upstream,
                        "测试失败",
                    )),
                    delay: Duration::from_millis(20),
                }
            } else {
                Plan::url(
                    &server.url,
                    Duration::from_millis(if mode == "fast" { 20 } else { 1500 }),
                )
            },
        );
        fixture.mock.plan(
            "second",
            "a",
            Quality::K320,
            Plan::url(
                &server.url,
                Duration::from_millis(if mode == "fast" { 30 } else { 1500 }),
            ),
        );
        fixture.mock.plan(
            "third",
            "a",
            Quality::K320,
            Plan::url(&server.url, Duration::from_millis(5)),
        );
        fixture.mock.plan(
            "fourth",
            "a",
            Quality::K320,
            Plan::url(&server.url, Duration::from_millis(1500)),
        );
        let started = Instant::now();
        let response = state
            .playback
            .prepare(
                request(
                    Quality::K320,
                    DeliveryPreference::Proxy,
                    PlaybackPurpose::Stream,
                    false,
                ),
                Some("service"),
                context(Method::GET, HeaderMap::new()),
            )
            .await
            .unwrap();
        let selected = state
            .playback
            .consume_ticket(&response.ticket, Some("service"), None)
            .unwrap()
            .selected;
        let elapsed = started.elapsed();
        let calls = fixture.mock.calls();
        if mode == "fast" {
            assert!(matches!(
                selected.candidate.plugin_id.as_str(),
                "first" | "second"
            ));
            assert_eq!(calls.len(), 2);
            assert_eq!(fixture.mock.maximum.load(Ordering::Acquire), 2);
        } else {
            assert_eq!(selected.candidate.plugin_id, "third");
            assert!(calls.iter().any(|(plugin, _, _)| plugin == "third"));
            if mode == "slow" {
                assert!(elapsed >= Duration::from_millis(250));
                assert_eq!(fixture.mock.maximum.load(Ordering::Acquire), 4);
            } else {
                assert!(elapsed < Duration::from_millis(350), "失败应立即补位");
                assert!(!calls.iter().any(|(plugin, _, _)| plugin == "fourth"));
            }
        }
        assert_eq!(fixture.mock.in_flight.load(Ordering::Acquire), 0);
        state.playback.shutdown().await;
        state.sources.shutdown().await;
        server.close().await;
    }
}

#[tokio::test]
async fn 降级或半开源虚标flac不盖过健康源且首波不抢跑() {
    for half_open in [false, true] {
        let fixture =
            make_fixture(&[("bad", SourceRole::Normal), ("good", SourceRole::Normal)]).await;
        let state = &fixture.state;
        fixture.mock.capabilities("bad", &["wy"], &[Quality::Flac]);
        fixture.mock.capabilities("good", &["wy"], &[Quality::K320]);
        for plugin in ["bad", "good"] {
            fixture.mock.restart(plugin);
        }
        state.sources.ensure_ready().await;
        state.settings.update(serde_json::json!({"urlCacheTTL":0,"sourceConcurrency":4,"sourceSelection":"quality"}).as_object().unwrap().clone()).await.unwrap();
        let bad = source_candidate(state, "bad");
        let now = now_ms();
        crate::sources::tests::restore_schedule(
            &state.sources,
            &bad,
            serde_json::json!([{
                "platform":"wy","action":"musicUrl","samples":vec![serde_json::json!({"at":now,"weight":-1.0,"ms":-1}); 3],
                "consecutive":3,"lastFail":now,"cooldown":if half_open { now-1 } else { now+30_000 },"retryUntil":if half_open { now-1 } else { 0 }
            }]),
        );
        let server = HttpAudio::start(audio("wav").await, StatusCode::OK, HeaderMap::new()).await;
        fixture.mock.plan(
            "bad",
            "a",
            Quality::Flac,
            Plan::url(&server.url, Duration::from_millis(5)),
        );
        fixture.mock.plan(
            "good",
            "a",
            Quality::K320,
            Plan::url(&server.url, Duration::from_millis(20)),
        );
        let response = state
            .playback
            .prepare(
                request(
                    Quality::Flac,
                    DeliveryPreference::Proxy,
                    PlaybackPurpose::Stream,
                    false,
                ),
                Some("service"),
                context(Method::GET, HeaderMap::new()),
            )
            .await
            .unwrap();
        assert_eq!(response.media.quality, Quality::K320);
        assert_eq!(
            fixture.mock.calls(),
            vec![("good".into(), "a".into(), Quality::K320)]
        );
        state.playback.shutdown().await;
        state.sources.shutdown().await;
        server.close().await;
    }
}

#[tokio::test]
async fn 失败车道降档排同层尾不插队且坏flac保留低档兜底() {
    for bad_audio in [false, true] {
        let fixture = make_fixture(&[
            ("first", SourceRole::Normal),
            ("second", SourceRole::Normal),
        ])
        .await;
        let state = &fixture.state;
        state
            .settings
            .update(
                serde_json::json!({"urlCacheTTL":0,"sourceConcurrency":1})
                    .as_object()
                    .unwrap()
                    .clone(),
            )
            .await
            .unwrap();
        let server = HttpAudio::start(audio("wav").await, StatusCode::OK, HeaderMap::new()).await;
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html"));
        let bad = HttpAudio::start(b"not audio".to_vec(), StatusCode::OK, headers).await;
        fixture.mock.plan(
            "first",
            "a",
            Quality::Flac,
            if bad_audio {
                Plan::url(&bad.url, Duration::from_millis(5))
            } else {
                Plan::error(ErrorCode::NoQuality)
            },
        );
        fixture.mock.plan(
            "first",
            "a",
            Quality::K320,
            Plan::url(&server.url, Duration::ZERO),
        );
        fixture.mock.plan(
            "second",
            "a",
            Quality::Flac,
            Plan::url(&server.url, Duration::ZERO),
        );
        let response = state
            .playback
            .prepare(
                request(
                    Quality::Flac,
                    DeliveryPreference::Proxy,
                    PlaybackPurpose::Stream,
                    false,
                ),
                Some("service"),
                context(Method::GET, HeaderMap::new()),
            )
            .await
            .unwrap();
        assert_eq!(response.media.quality, Quality::Flac);
        assert_eq!(
            fixture.mock.calls(),
            vec![
                ("first".into(), "a".into(), Quality::Flac),
                ("second".into(), "a".into(), Quality::Flac)
            ]
        );
        // 单源实测没有额外对冲等待，且坏高档允许退到可播放低档。
        fixture.mock.plan(
            "first",
            "a",
            Quality::Flac,
            Plan::url(&bad.url, Duration::ZERO),
        );
        let tested = state
            .playback
            .test_source(
                1,
                &instance_id(state, "first"),
                "tr-wy-a",
                Some(Quality::Flac),
            )
            .await
            .unwrap();
        assert_eq!(tested.media.quality, Quality::K320);
        state.playback.shutdown().await;
        state.sources.shutdown().await;
        server.close().await;
        bad.close().await;
    }
}

fn playback_with_probe(state: &AppState, probe: AudioProbe) -> Playback {
    let mut playback = Playback::new(
        state.db.clone(),
        state.catalog.clone(),
        state.sources.clone(),
        state.outbound.clone(),
        state.settings.clone(),
    );
    Arc::get_mut(&mut playback.0).unwrap().probe = probe;
    playback
}

#[tokio::test]
async fn 单解码槽位下两路有效音频排队竞速成功() {
    let fixture = make_fixture(&[
        ("first", SourceRole::Normal),
        ("second", SourceRole::Normal),
    ])
    .await;
    let state = &fixture.state;
    let probe = AudioProbe::new(state.outbound.clone()).with_slots(1);
    let slot = probe.decoder_slots().acquire_owned().await.unwrap();
    let playback = playback_with_probe(state, probe);
    let server = HttpAudio::start(audio("wav").await, StatusCode::OK, HeaderMap::new()).await;
    for plugin in ["first", "second"] {
        fixture.mock.plan(
            plugin,
            "a",
            Quality::K320,
            Plan::url(&server.url, Duration::ZERO),
        );
    }
    let prepare = playback.prepare(
        request(
            Quality::K320,
            DeliveryPreference::Auto,
            PlaybackPurpose::Stream,
            false,
        ),
        Some("service"),
        context(Method::GET, HeaderMap::new()),
    );
    let release = async {
        tokio::time::timeout(Duration::from_secs(2), async {
            while server.requests.load(Ordering::Relaxed) < 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        // 两个前缀均已到达；槽位必须排队，不能把较早到达者判为本机忙。
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(slot);
    };
    let (result, ()) = tokio::join!(prepare, release);
    assert!(result.is_ok(), "单槽竞速应成功：{result:?}");
    assert_eq!(fixture.mock.calls().len(), 2);
    for plugin in ["first", "second"] {
        assert!(
            state
                .sources
                .schedule(&instance_id(state, plugin))
                .unwrap()
                .iter()
                .all(|s| s.failed == 0)
        );
    }
    playback.shutdown().await;
    state.playback.shutdown().await;
    state.sources.shutdown().await;
}

#[tokio::test]
async fn 解码槽位一直占满返回_busy_不扣源分不缓存失败() {
    let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
    let state = &fixture.state;
    let probe = AudioProbe::new(state.outbound.clone()).with_slots(1);
    let _slot = probe.decoder_slots().acquire_owned().await.unwrap();
    let playback = playback_with_probe(state, probe);
    let server = HttpAudio::start(audio("wav").await, StatusCode::OK, HeaderMap::new()).await;
    fixture.mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::ZERO),
    );
    let candidate = source_candidate(state, "normal");
    let lane = selection::Lane {
        candidate: candidate.clone(),
        track: track("wy", "a"),
        qualities: VecDeque::new(),
        original: Quality::K320,
    };
    let options = attempt_options(state, 1);
    let events = TraceEvents::default();
    let started = Instant::now();
    let miss = playback
        .attempt(&lane, Quality::K320, &options, "busy", &events)
        .await
        .err()
        .unwrap();
    assert!(started.elapsed() >= Duration::from_millis(2800));
    assert!(miss.failure.busy && miss.failure.inconclusive && !miss.failure.timed_out);
    assert_eq!(miss.fatal.unwrap().0.code, ErrorCode::Busy);
    assert!(
        events
            .snapshot()
            .iter()
            .any(|e| e.stage == "media_probe" && e.error.as_deref() == Some("busy"))
    );
    assert!(state.sources.schedule(&candidate.id).unwrap().is_empty());
    assert!(playback.0.caches.lock().unwrap().probes.is_empty());
    playback.shutdown().await;
    state.playback.shutdown().await;
    state.sources.shutdown().await;
}

#[tokio::test]
async fn 缓存探测本机繁忙或解码器缺失保留直链且不记失效事件() {
    let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
    let state = &fixture.state;
    let candidate = source_candidate(state, "normal");
    let track = track("wy", "a");
    let mut options = attempt_options(state, 1);
    options.fingerprint = state.playback.sync_configuration().await.unwrap();
    options.ttl = 60;
    let url = "https://media.invalid/cached";
    for error in [
        ProbeError::Busy,
        ProbeError::DecoderUnavailable,
        ProbeError::InvalidAudio,
    ] {
        let cached = PlaybackUrl {
            track_id: track.host_id(),
            quality: Quality::K320,
            url: url.into(),
            resolved_quality: Quality::K320,
            instance_id: candidate.id.clone(),
            created_at: now_ms(),
            expires_at: now_ms() + 60_000,
            last_used_at: now_ms(),
        };
        state
            .db
            .put_playback_url(options.fingerprint.clone(), cached.clone(), now_ms())
            .await
            .unwrap();
        let probe_key = format!(
            "{}:{}:{}:{}:{}:{}:false",
            options.fingerprint,
            candidate.id,
            candidate.fingerprint,
            track.duration_ms,
            Quality::K320,
            url
        );
        state
            .playback
            .0
            .caches
            .lock()
            .unwrap()
            .probes
            .insert(probe_key, (now_ms() + 1000, Err(error.clone())));
        let events = TraceEvents::default();
        let result = state
            .playback
            .cached_url(&track, Quality::K320, &options, "cache", &events)
            .await;
        let retained = state
            .db
            .playback_url(
                options.fingerprint.clone(),
                track.host_id(),
                Quality::K320,
                now_ms(),
            )
            .await
            .unwrap();
        if matches!(error, ProbeError::Busy | ProbeError::DecoderUnavailable) {
            assert!(result.is_err());
            assert_eq!(retained.unwrap().created_at, cached.created_at);
            assert!(
                events
                    .snapshot()
                    .iter()
                    .all(|e| e.stage != "url_cache_invalidated")
            );
        } else {
            assert!(matches!(result, Ok(None)));
            assert!(retained.is_none());
            assert!(
                events
                    .snapshot()
                    .iter()
                    .any(|e| e.stage == "url_cache_invalidated")
            );
        }
        assert!(state.sources.schedule(&candidate.id).unwrap().is_empty());
    }
    state.playback.shutdown().await;
    state.sources.shutdown().await;
}

#[tokio::test]
async fn 主力隔离及其持久化恢复不阻止兜底成功() {
    for restored in [false, true] {
        let fixture = make_fixture(&[
            ("normal", SourceRole::Normal),
            ("fallback", SourceRole::Fallback),
        ])
        .await;
        let state = &fixture.state;
        let candidate = source_candidate(state, "normal");
        for n in 0..4 {
            if n > 0 {
                crate::sources::tests::separate_failure_batch(&state.sources, &candidate.id);
            }
            state.sources.report_media(&candidate, "wy", false, -1);
        }
        if restored {
            crate::sources::tests::roundtrip_schedule(&state.sources, &candidate.id);
        }
        let server = HttpAudio::start(audio("wav").await, StatusCode::OK, HeaderMap::new()).await;
        fixture.mock.plan(
            "fallback",
            "a",
            Quality::K320,
            Plan::url(&server.url, Duration::ZERO),
        );
        let prepared = state
            .playback
            .prepare(
                request(
                    Quality::K320,
                    DeliveryPreference::Auto,
                    PlaybackPurpose::Stream,
                    true,
                ),
                Some("service"),
                context(Method::GET, HeaderMap::new()),
            )
            .await
            .unwrap();
        let ticket = state
            .playback
            .consume_ticket(&prepared.ticket, Some("service"), None)
            .unwrap();
        assert_eq!(ticket.selected.candidate.plugin_id, "fallback");
        assert!(
            fixture
                .mock
                .calls()
                .iter()
                .all(|(plugin, _, _)| plugin == "fallback")
        );
        let events = state
            .db
            .playback_log_detail(ticket.log.unwrap().id, Some(1), now_ms())
            .await
            .unwrap()
            .unwrap()
            .1;
        assert!(
            events
                .iter()
                .any(|e| e.stage == "source_paused" && e.error.as_deref() == Some("paused"))
        );
        assert_eq!(state.sources.schedule(&candidate.id).unwrap()[0].failed, 4);
        state.playback.shutdown().await;
        state.sources.shutdown().await;
    }
}

#[tokio::test]
async fn 短暂限流及其持久化恢复时跳过主力改走兜底() {
    for restored in [false, true] {
        let fixture = make_fixture(&[
            ("normal", SourceRole::Normal),
            ("fallback", SourceRole::Fallback),
        ])
        .await;
        let state = &fixture.state;
        let candidate = source_candidate(state, "normal");
        state.sources.backoff_media(&candidate, "wy", 300_000);
        if restored {
            crate::sources::tests::roundtrip_schedule(&state.sources, &candidate.id);
        }
        let server = HttpAudio::start(audio("wav").await, StatusCode::OK, HeaderMap::new()).await;
        fixture.mock.plan(
            "fallback",
            "a",
            Quality::K320,
            Plan::url(&server.url, Duration::ZERO),
        );
        let prepared = state
            .playback
            .prepare(
                request(
                    Quality::K320,
                    DeliveryPreference::Auto,
                    PlaybackPurpose::Stream,
                    false,
                ),
                Some("service"),
                context(Method::GET, HeaderMap::new()),
            )
            .await
            .unwrap();
        assert_eq!(
            state
                .playback
                .consume_ticket(&prepared.ticket, Some("service"), None)
                .unwrap()
                .selected
                .candidate
                .plugin_id,
            "fallback"
        );
        assert!(
            fixture
                .mock
                .calls()
                .iter()
                .all(|(plugin, _, _)| plugin == "fallback")
        );
        // 限流结束后应回到主力，不能留下换源结论。
        assert!(
            state
                .playback
                .0
                .caches
                .lock()
                .unwrap()
                .substitutes
                .is_empty()
        );
        let error = state
            .playback
            .test_source(1, &candidate.id, "tr-wy-a", Some(Quality::K320))
            .await
            .err()
            .unwrap();
        assert_eq!(
            error.0.message,
            "该音源实例当前处于限流或故障暂停，请稍后重试"
        );
        state.playback.shutdown().await;
        state.sources.shutdown().await;
    }
}

#[tokio::test]
async fn 隔离半开占用的竞态拒绝按确认失败并保留暂停诊断() {
    let fixture = make_fixture(&[
        ("normal", SourceRole::Normal),
        ("fallback", SourceRole::Fallback),
    ])
    .await;
    let state = &fixture.state;
    let candidate = source_candidate(state, "normal");
    let now = now_ms();
    crate::sources::tests::restore_schedule(
        &state.sources,
        &candidate,
        serde_json::json!([{
            "platform":"wy","action":"musicUrl","samples":[],"consecutive":4,"lastFail":now,
            "cooldown":0,"retryUntil":now-1,"quarantineSteps":1,"quarantined":true
        }]),
    );
    let _call = state
        .sources
        .begin_call(&candidate, "wy", "musicUrl")
        .unwrap();
    let lane = selection::Lane {
        candidate: candidate.clone(),
        track: track("wy", "a"),
        qualities: VecDeque::new(),
        original: Quality::K320,
    };
    let events = TraceEvents::default();
    let miss = state
        .playback
        .attempt(
            &lane,
            Quality::K320,
            &attempt_options(state, 1),
            "half",
            &events,
        )
        .await
        .err()
        .unwrap();
    assert!(!miss.failure.inconclusive);
    assert_eq!(
        selection::test_failure_diagnostic(
            &PlaybackError::unavailable("exhausted"),
            &events.snapshot()
        )
        .1,
        "paused"
    );
    let server = HttpAudio::start(audio("wav").await, StatusCode::OK, HeaderMap::new()).await;
    fixture.mock.plan(
        "fallback",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::ZERO),
    );
    assert!(
        state
            .playback
            .prepare(
                request(
                    Quality::K320,
                    DeliveryPreference::Auto,
                    PlaybackPurpose::Stream,
                    false
                ),
                Some("service"),
                context(Method::GET, HeaderMap::new()),
            )
            .await
            .is_ok()
    );
    assert!(
        fixture
            .mock
            .calls()
            .iter()
            .all(|(plugin, _, _)| plugin == "fallback")
    );
    drop(_call);
    state.playback.shutdown().await;
    state.sources.shutdown().await;
}

async fn wait_for_source_call(mock: &Mock, count: usize) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while mock.calls().len() < count {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn 在途预取被播放等待保护且交付条件不同仍只取链一次() {
    let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
    let state = &fixture.state;
    let server = HttpAudio::start(audio("wav").await, StatusCode::OK, HeaderMap::new()).await;
    fixture.mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::from_millis(600)),
    );
    let playback = state.playback.clone();
    let prefetch = tokio::spawn(async move {
        playback
            .prefetch(
                1,
                "tr-wy-a".into(),
                Some(Quality::K320),
                context(Method::GET, HeaderMap::new()),
            )
            .await
    });
    wait_for_source_call(&fixture.mock, 1).await;
    let prepare = state.playback.prepare(
        request(
            Quality::K320,
            DeliveryPreference::Proxy,
            PlaybackPurpose::Stream,
            false,
        ),
        Some("service"),
        context(Method::GET, HeaderMap::new()),
    );
    tokio::pin!(prepare);
    // 先驱动正式播放注册等待者，再取消网页预取请求。
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut prepare)
            .await
            .is_err()
    );
    prefetch.abort();
    assert!(prefetch.await.unwrap_err().is_cancelled());
    let prepared = prepare.await.unwrap();
    assert_eq!(fixture.mock.calls().len(), 1);
    let ticket = state
        .playback
        .consume_ticket(&prepared.ticket, Some("service"), None)
        .unwrap();
    assert!(ticket.selected.cached);
    assert_eq!(ticket.delivery, MediaDelivery::Proxy);
    assert_eq!(
        server.requests.load(Ordering::Relaxed),
        3,
        "预取直连探测、播放代理重探测与代理开流各一次"
    );
    assert!(
        state
            .sources
            .schedule(&instance_id(state, "normal"))
            .unwrap()
            .is_empty()
    );
    state.playback.shutdown().await;
    state.sources.shutdown().await;
}

#[tokio::test]
async fn 在途预取很慢时播放等约一秒后自行取链成功() {
    let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
    let state = &fixture.state;
    let server = HttpAudio::start(audio("wav").await, StatusCode::OK, HeaderMap::new()).await;
    fixture.mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::from_secs(3)),
    );
    let playback = state.playback.clone();
    let prefetch = tokio::spawn(async move {
        playback
            .prefetch(
                1,
                "tr-wy-a".into(),
                Some(Quality::K320),
                context(Method::GET, HeaderMap::new()),
            )
            .await
    });
    wait_for_source_call(&fixture.mock, 1).await;
    // 首次调用已经捕获慢计划，后续正式调用改为立即成功。
    fixture.mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::ZERO),
    );
    let started = Instant::now();
    let prepared = state
        .playback
        .prepare(
            request(
                Quality::K320,
                DeliveryPreference::Auto,
                PlaybackPurpose::Stream,
                false,
            ),
            Some("service"),
            context(Method::GET, HeaderMap::new()),
        )
        .await
        .unwrap();
    assert!(started.elapsed() >= Duration::from_millis(900));
    assert!(
        started.elapsed() < Duration::from_millis(2200),
        "不能等到慢预取完成"
    );
    assert_eq!(fixture.mock.calls().len(), 2);
    assert!(
        !state
            .playback
            .consume_ticket(&prepared.ticket, Some("service"), None)
            .unwrap()
            .selected
            .cached
    );
    prefetch.abort();
    let _ = prefetch.await;
    state.playback.shutdown().await;
    state.sources.shutdown().await;
}

#[tokio::test]
async fn 在途预取失败不影响播放也不把失败记分或并入播放诊断() {
    let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
    let state = &fixture.state;
    let server = HttpAudio::start(audio("wav").await, StatusCode::OK, HeaderMap::new()).await;
    let mut failed = Plan::error(ErrorCode::Upstream);
    failed.delay = Duration::from_millis(300);
    fixture.mock.plan("normal", "a", Quality::K320, failed);
    let playback = state.playback.clone();
    let prefetch = tokio::spawn(async move {
        playback
            .prefetch(
                1,
                "tr-wy-a".into(),
                Some(Quality::K320),
                context(Method::GET, HeaderMap::new()),
            )
            .await
    });
    wait_for_source_call(&fixture.mock, 1).await;
    fixture.mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::ZERO),
    );
    let prepared = state
        .playback
        .prepare(
            request(
                Quality::K320,
                DeliveryPreference::Auto,
                PlaybackPurpose::Stream,
                true,
            ),
            Some("service"),
            context(Method::GET, HeaderMap::new()),
        )
        .await
        .unwrap();
    assert!(prefetch.await.unwrap().is_err());
    assert_eq!(fixture.mock.calls().len(), 2);
    let status = state
        .sources
        .schedule(&instance_id(state, "normal"))
        .unwrap()
        .remove(0);
    assert_eq!((status.success, status.failed), (1, 0));
    let ticket = state
        .playback
        .consume_ticket(&prepared.ticket, Some("service"), None)
        .unwrap();
    let events = state
        .db
        .playback_log_detail(ticket.log.unwrap().id, Some(1), now_ms())
        .await
        .unwrap()
        .unwrap()
        .1;
    assert!(
        events
            .iter()
            .all(|e| e.error.as_deref() != Some("upstream"))
    );
    assert!(
        state
            .playback
            .0
            .caches
            .lock()
            .unwrap()
            .final_failed
            .is_empty()
    );
    state.playback.shutdown().await;
    state.sources.shutdown().await;
}

#[tokio::test]
async fn 隔离与繁忙主力并存时仍转入兜底且兜底失败保留原因() {
    let fixture = make_fixture(&[
        ("isolated", SourceRole::Normal),
        ("busy", SourceRole::Normal),
        ("fallback", SourceRole::Fallback),
    ])
    .await;
    let state = &fixture.state;
    let candidate = source_candidate(state, "isolated");
    for n in 0..4 {
        if n > 0 {
            crate::sources::tests::separate_failure_batch(&state.sources, &candidate.id);
        }
        state.sources.report_media(&candidate, "wy", false, -1);
    }
    fixture
        .mock
        .plan("busy", "a", Quality::K320, Plan::error(ErrorCode::Busy));
    let prepare = || async {
        state
            .playback
            .prepare(
                request(
                    Quality::K320,
                    DeliveryPreference::Auto,
                    PlaybackPurpose::Stream,
                    false,
                ),
                Some("service"),
                context(Method::GET, HeaderMap::new()),
            )
            .await
    };
    // 兜底也没有时仍报告繁忙供客户端重试，且不缓存“这首歌放不了”。
    let error = prepare().await.unwrap_err();
    assert_eq!(error.0.code, ErrorCode::Busy);
    let server = HttpAudio::start(audio("wav").await, StatusCode::OK, HeaderMap::new()).await;
    fixture.mock.plan(
        "fallback",
        "a",
        Quality::K320,
        Plan::url(&server.url, Duration::ZERO),
    );
    assert!(prepare().await.is_ok());
    let mut calls: Vec<_> = fixture
        .mock
        .calls()
        .into_iter()
        .map(|(p, _, _)| p)
        .collect();
    calls.dedup();
    assert_eq!(calls, ["busy", "fallback", "busy", "fallback"]);
    state.playback.shutdown().await;
    state.sources.shutdown().await;
    server.close().await;
}

#[tokio::test]
async fn 在途预取媒体失败不污染相同直链的正式探测与评分() {
    use axum::{Router, body::Body, response::Response, routing::get};
    use std::sync::atomic::AtomicUsize;
    for delay in [Duration::from_millis(300), Duration::from_millis(1600)] {
        let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
        let state = &fixture.state;
        let bytes = audio("wav").await;
        let requests = Arc::new(AtomicUsize::new(0));
        let count = requests.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/audio", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().route(
                    "/audio",
                    get(move || {
                        let count = count.clone();
                        let bytes = bytes.clone();
                        async move {
                            if count.fetch_add(1, Ordering::AcqRel) == 0 {
                                tokio::time::sleep(delay).await;
                                let mut response = Response::new(Body::from("不是音频"));
                                response.headers_mut().insert(
                                    header::CONTENT_TYPE,
                                    HeaderValue::from_static("text/html"),
                                );
                                response
                            } else {
                                Response::new(Body::from(bytes))
                            }
                        }
                    }),
                ),
            )
            .await
            .unwrap();
        });
        fixture.mock.plan(
            "normal",
            "a",
            Quality::K320,
            Plan::url(&url, Duration::ZERO),
        );
        let playback = state.playback.clone();
        let prefetch = tokio::spawn(async move {
            playback
                .prefetch(
                    1,
                    "tr-wy-a".into(),
                    Some(Quality::K320),
                    context(Method::GET, HeaderMap::new()),
                )
                .await
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            while requests.load(Ordering::Acquire) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let prepared = state
            .playback
            .prepare(
                request(
                    Quality::K320,
                    DeliveryPreference::Auto,
                    PlaybackPurpose::Stream,
                    false,
                ),
                Some("service"),
                context(Method::GET, HeaderMap::new()),
            )
            .await
            .unwrap();
        assert!(prefetch.await.unwrap().is_err());
        // 非音频预取仍会按声明继续降档；这里只核对正式请求档的独立取链次数。
        assert_eq!(
            fixture
                .mock
                .calls()
                .iter()
                .filter(|(_, _, quality)| *quality == Quality::K320)
                .count(),
            2
        );
        assert_eq!(requests.load(Ordering::Acquire), 2);
        assert!(
            !state
                .playback
                .consume_ticket(&prepared.ticket, Some("service"), None)
                .unwrap()
                .selected
                .cached
        );
        let status = state
            .sources
            .schedule(&instance_id(state, "normal"))
            .unwrap()
            .remove(0);
        assert_eq!((status.success, status.failed), (1, 0));
        assert!(
            state
                .playback
                .0
                .caches
                .lock()
                .unwrap()
                .probes
                .values()
                .all(|(_, result)| result.is_ok())
        );
        state.playback.shutdown().await;
        state.sources.shutdown().await;
        server.abort();
    }
}

#[tokio::test]
async fn 等待预取不延长准备总期限且最后等待者离开即取消() {
    let fixture = make_fixture(&[("normal", SourceRole::Normal)]).await;
    let state = &fixture.state;
    fixture.mock.plan(
        "normal",
        "a",
        Quality::K320,
        Plan::url("https://media.invalid/slow", Duration::from_secs(3)),
    );
    let playback = state.playback.clone();
    let prefetch = tokio::spawn(async move {
        playback
            .prefetch(
                1,
                "tr-wy-a".into(),
                Some(Quality::K320),
                context(Method::GET, HeaderMap::new()),
            )
            .await
    });
    wait_for_source_call(&fixture.mock, 1).await;
    let started = Instant::now();
    let deadline = started + Duration::from_millis(300);
    let mut prepare = Box::pin(state.playback.prepare_request(
        request(
            Quality::K320,
            DeliveryPreference::Auto,
            PlaybackPurpose::Stream,
            false,
        ),
        Some("service"),
        context(Method::GET, HeaderMap::new()),
        deadline,
    ));
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut prepare)
            .await
            .is_err()
    );
    prefetch.abort();
    let _ = prefetch.await;
    assert!(tokio::time::timeout_at(deadline, prepare).await.is_err());
    assert!(started.elapsed() < Duration::from_millis(800));
    tokio::time::timeout(Duration::from_secs(1), async {
        while !state.playback.0.flights.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(fixture.mock.in_flight.load(Ordering::Acquire), 0);
    assert!(
        state
            .sources
            .schedule(&instance_id(state, "normal"))
            .unwrap()
            .is_empty()
    );
    state.playback.shutdown().await;
    state.sources.shutdown().await;
}
