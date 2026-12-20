use super::*;
use crate::{AppState, settings::SettingsService, sources::tests::track};
use axum::{Router, body::Body, response::Response, routing::get};
use http::{HeaderMap, HeaderValue};
use tokio::{net::TcpListener, task::JoinHandle};
use tokio_util::sync::CancellationToken;

pub(crate) async fn audio(format: &str) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("sample.{format}"));
    let mut command = Command::new("ffmpeg");
    command.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostdin",
        "-f",
        "lavfi",
        "-i",
        "anullsrc=r=44100:cl=stereo",
        "-t",
        "1",
    ]);
    match format {
        "mp3" => {
            command.args(["-c:a", "libmp3lame", "-b:a", "128k"]);
        }
        "flac" => {
            command.args(["-c:a", "flac"]);
        }
        "wav" => {}
        _ => panic!("测试只生成固定格式"),
    };
    let output = command.arg(&path).output().await.unwrap();
    assert!(
        output.status.success(),
        "生成测试音频失败：{}",
        String::from_utf8_lossy(&output.stderr)
    );
    tokio::fs::read(path).await.unwrap()
}

pub(crate) struct HttpAudio {
    pub url: String,
    pub requests: Arc<std::sync::atomic::AtomicUsize>,
    stop: CancellationToken,
    task: Option<JoinHandle<()>>,
}
impl HttpAudio {
    pub(crate) async fn start(bytes: Vec<u8>, status: StatusCode, headers: HeaderMap) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let cancel = stop.clone();
        let requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let request_count = requests.clone();
        let router = Router::new().route(
            "/audio",
            get(move || {
                let bytes = bytes.clone();
                let headers = headers.clone();
                request_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                async move {
                    let mut response = Response::new(Body::from(bytes));
                    *response.status_mut() = status;
                    *response.headers_mut() = headers;
                    response
                }
            }),
        );
        let task = tokio::spawn(async move {
            axum::serve(listener, router)
                .with_graceful_shutdown(cancel.cancelled_owned())
                .await
                .unwrap();
        });
        Self {
            url: format!("http://{address}/audio"),
            requests,
            stop,
            task: Some(task),
        }
    }
    pub(crate) async fn close(mut self) {
        self.stop.cancel();
        if let Some(task) = self.task.take() {
            task.await.unwrap();
        }
    }
}
impl Drop for HttpAudio {
    fn drop(&mut self) {
        self.stop.cancel();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

pub(crate) async fn private_network(settings: &SettingsService) {
    settings
        .update(
            serde_json::json!({"networkAllowPrivate":true})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await
        .unwrap();
}
fn candidate() -> Candidate {
    Candidate {
        id: "src-test".into(),
        plugin_id: "test-source".into(),
        name: "离线音源".into(),
        fingerprint: "content-v1".into(),
        role: lxsc_proto::SourceRole::Normal,
        tier: 1,
        health: crate::sources::HealthTier::Healthy,
        score: 0.0,
        hedge_delay: Duration::from_millis(400),
        capabilities: vec![],
        created_at: 1,
    }
}

#[tokio::test]
async fn 真实_ffmpeg_解码_mp3_flac_且上游忽略_range_仍只读前缀() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::for_test(dir.path()).await;
    private_network(&state.settings).await;
    for format in ["mp3", "flac"] {
        let bytes = audio(format).await;
        let length = bytes.len();
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        );
        headers.insert(header::ETAG, HeaderValue::from_static("\"raw-etag\""));
        headers.insert(
            header::LAST_MODIFIED,
            HeaderValue::from_static("Sun, 06 Nov 1994 08:49:37 GMT"),
        );
        let server = HttpAudio::start(bytes, StatusCode::OK, headers).await;
        let media = AudioProbe::new(state.outbound.clone())
            .inspect(
                &server.url,
                &candidate(),
                &track("wy", "a"),
                lxsc_proto::Quality::K320,
                true,
            )
            .await
            .unwrap();
        assert_eq!(
            media.content_type,
            if format == "mp3" {
                "audio/mpeg"
            } else {
                "audio/flac"
            }
        );
        assert_eq!(media.length, Some(length as u64));
        assert_eq!(media.etag.as_deref(), Some("\"raw-etag\""));
        assert_eq!(
            media.last_modified.as_deref(),
            Some("Sun, 06 Nov 1994 08:49:37 GMT")
        );
        assert_eq!(media.digest.len(), 64);
        server.close().await;
    }
}

#[tokio::test]
async fn 伪装_html_和坏字节以及试听片段都拒绝() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::for_test(dir.path()).await;
    private_network(&state.settings).await;
    for (bytes, mime) in [
        (b"<html>not audio</html>".to_vec(), "text/html"),
        (b"<html>not audio</html>".to_vec(), "audio/mpeg"),
        (vec![0x99; 1024], "audio/flac"),
    ] {
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
        let server = HttpAudio::start(bytes, StatusCode::OK, headers).await;
        let result = AudioProbe::new(state.outbound.clone())
            .inspect(
                &server.url,
                &candidate(),
                &track("wy", "a"),
                lxsc_proto::Quality::K320,
                false,
            )
            .await;
        assert!(matches!(
            result,
            Err(ProbeError::NonAudio | ProbeError::InvalidAudio)
        ));
        server.close().await;
    }
    let server = HttpAudio::start(audio("mp3").await, StatusCode::OK, HeaderMap::new()).await;
    let mut expected = track("wy", "a");
    expected.duration_ms = 180_000;
    assert_eq!(
        AudioProbe::new(state.outbound.clone())
            .inspect(
                &server.url,
                &candidate(),
                &expected,
                lxsc_proto::Quality::K320,
                false
            )
            .await
            .unwrap_err(),
        ProbeError::IncompleteAudio
    );
    server.close().await;
}

#[tokio::test]
async fn 缺失_不可执行解码器归类部署故障不访问媒体地址() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::for_test(dir.path()).await;
    let missing =
        AudioProbe::new(state.outbound.clone()).with_program(dir.path().join("不存在的ffmpeg"));
    assert_eq!(
        missing
            .inspect(
                "http://127.0.0.1:9/audio",
                &candidate(),
                &track("wy", "a"),
                lxsc_proto::Quality::K320,
                false
            )
            .await
            .unwrap_err(),
        ProbeError::DecoderUnavailable
    );
    let path = dir.path().join("没有执行权限");
    tokio::fs::write(&path, b"not executable").await.unwrap();
    let unavailable = AudioProbe::new(state.outbound.clone()).with_program(path);
    assert_eq!(
        unavailable
            .inspect(
                "http://127.0.0.1:9/audio",
                &candidate(),
                &track("wy", "a"),
                lxsc_proto::Quality::K320,
                false
            )
            .await
            .unwrap_err(),
        ProbeError::DecoderUnavailable
    );
}

#[test]
fn 媒体请求与原始头判定不会继承客户端凭据() {
    let direct = media_request("https://media.invalid/audio", "wy", true).unwrap();
    assert!(!direct.headers().contains_key(header::REFERER));
    let proxy = media_request("https://media.invalid/audio", "wy", false).unwrap();
    assert_eq!(proxy.headers()[header::REFERER], "https://music.163.com/");
    assert_eq!(proxy.headers()[header::ACCEPT_ENCODING], "identity");
    for mime in [
        "text/html",
        "image/png",
        "application/json",
        "application/problem+json",
        "application/xml",
    ] {
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
        assert_eq!(check_content(&headers), Err(ProbeError::NonAudio));
    }
    let mut headers = HeaderMap::new();
    headers.insert(header::RETRY_AFTER, HeaderValue::from_static("9999999"));
    assert_eq!(retry_after(&headers), 300_000);
    headers.insert(header::RETRY_AFTER, HeaderValue::from_static("0"));
    assert_eq!(retry_after(&headers), 1000);
    assert!(media_request("http://user:secret@media.invalid/a", "wy", false).is_err());
}
