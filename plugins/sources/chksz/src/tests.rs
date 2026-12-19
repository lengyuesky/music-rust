use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::UNIX_EPOCH,
};

use axum::{
    Router,
    body::Body,
    extract::State,
    http::{HeaderMap, Response, StatusCode, Uri},
};
use lxsc_plugin_sdk::OutboundClient;
use lxsc_proto::{Manifest, NetworkConfig, Track, TrackArtist};
use serde_json::json;
use tokio::{net::TcpListener, task::JoinHandle};

use super::*;

struct Reply {
    status: StatusCode,
    body: Vec<u8>,
    retry_after: Option<String>,
}

struct Seen {
    method: Method,
    uri: Uri,
    headers: HeaderMap,
}

struct UpstreamState {
    reply: Mutex<Reply>,
    seen: Mutex<Vec<Seen>>,
}

struct Upstream {
    base_url: String,
    state: Arc<UpstreamState>,
    task: JoinHandle<()>,
}

impl Upstream {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(UpstreamState {
            reply: Mutex::new(Reply {
                status: StatusCode::OK,
                body: br#"{"code":200,"url":"https://audio.invalid/song.mp3"}"#.to_vec(),
                retry_after: None,
            }),
            seen: Mutex::default(),
        });
        let app = Router::new().fallback(reply).with_state(state.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            base_url,
            state,
            task,
        }
    }

    fn respond(&self, status: u16, body: impl AsRef<[u8]>, retry_after: Option<&str>) {
        *self.state.reply.lock().unwrap() = Reply {
            status: StatusCode::from_u16(status).unwrap(),
            body: body.as_ref().to_vec(),
            retry_after: retry_after.map(str::to_owned),
        };
    }

    fn calls(&self) -> usize {
        self.state.seen.lock().unwrap().len()
    }

    fn last_url(&self) -> Url {
        let seen = self.state.seen.lock().unwrap();
        let last = seen.last().unwrap();
        assert_eq!(last.method, Method::GET);
        assert_eq!(last.headers[header::ACCEPT], "application/json");
        Url::parse(&format!("http://fixture.invalid{}", last.uri)).unwrap()
    }
}

impl Drop for Upstream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn reply(
    State(state): State<Arc<UpstreamState>>,
    request: axum::http::Request<Body>,
) -> Response<Body> {
    state.seen.lock().unwrap().push(Seen {
        method: request.method().clone(),
        uri: request.uri().clone(),
        headers: request.headers().clone(),
    });
    let reply = state.reply.lock().unwrap();
    let mut response = Response::builder()
        .status(reply.status)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(retry) = &reply.retry_after {
        response = response.header(header::RETRY_AFTER, retry);
    }
    response.body(Body::from(reply.body.clone())).unwrap()
}

fn outbound() -> OutboundClient {
    OutboundClient::new(&NetworkConfig {
        allow_private: true,
        timeout_ms: 3_000,
        ..NetworkConfig::default()
    })
    .unwrap()
}

fn request(platform: &str, key: &str, quality: Quality) -> MusicUrlRequest {
    MusicUrlRequest {
        track: Track {
            id: Some(format!("tr-{platform}-{key}")),
            platform: platform.into(),
            key: key.into(),
            name: "本地测试曲目".into(),
            artists: vec![TrackArtist {
                name: "测试歌手".into(),
                id: None,
            }],
            album: None,
            duration_ms: 0,
            cover: None,
            qualities: vec![],
            // 特意与 Track.key 不一致，确保不误用 songId 或 extra 中的其它字段。
            extra: Some(json!({"songmid": "wrong-mid", "songId": 999, "hash": "wrong-hash"})),
        },
        quality,
    }
}

async fn resolve(
    client: &ChkszClient,
    http: &OutboundClient,
    request: &MusicUrlRequest,
) -> PluginResult<MusicUrlResponse> {
    client
        .resolve(request, |request| http.execute(request))
        .await
}

#[derive(Clone)]
struct FakeClock {
    initial: Instant,
    wall: SystemTime,
    elapsed_ms: Arc<AtomicU64>,
}

impl FakeClock {
    fn new() -> Self {
        Self {
            initial: Instant::now(),
            wall: UNIX_EPOCH + Duration::from_secs(1_700_000_000),
            elapsed_ms: Arc::default(),
        }
    }

    fn now(&self) -> (Instant, SystemTime) {
        let elapsed = Duration::from_millis(self.elapsed_ms.load(Ordering::SeqCst));
        (self.initial + elapsed, self.wall + elapsed)
    }

    fn advance(&self, milliseconds: u64) {
        self.elapsed_ms.fetch_add(milliseconds, Ordering::SeqCst);
    }

    fn client(&self, upstream: &Upstream, key: &str) -> ChkszClient {
        let mut client = ChkszClient::new(&upstream.base_url, key).unwrap();
        let clock = self.clone();
        client.clock = Arc::new(move || clock.now());
        client
    }
}

fn assert_error(error: &PluginError, code: ErrorCode, key: &str) {
    assert_eq!(error.code, code);
    assert!(!error.message.contains(key), "错误消息不能泄露测试密钥");
    assert!(!error.message.contains("apikey"));
    assert!(!error.message.contains("http://"));
    assert!(!error.message.contains("https://"));
}

#[test]
fn 清单声明唯一兜底实例与必填秘密字段() {
    let value: Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
    let manifest: Manifest = serde_json::from_value(value.clone()).unwrap();
    manifest.validate().unwrap();
    assert_eq!(value["id"], "chksz");
    assert_eq!(value["kind"], "source");
    assert_eq!(value["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(value["source"]["role"], "fallback");
    assert_eq!(value["source"]["instances"], "single");
    assert!(value["source"]["instance"]["payload"].is_null());
    assert_eq!(value["settings"].as_array().unwrap().len(), 0);
    let fields = value["source"]["instance"]["fields"].as_array().unwrap();
    assert_eq!(fields.len(), 1);
    assert_eq!(fields[0]["key"], "apiKey");
    assert_eq!(fields[0]["type"], "secret");
    assert_eq!(fields[0]["required"], true);
    assert_eq!(DEFAULT_BASE_URL, "https://api.chksz.com");
}

#[test]
fn 密钥只接受一至二百五十六字节可见字符() {
    for good in ["k".to_owned(), "k".repeat(256), "!~+&?=*%/:".into()] {
        assert!(ChkszClient::new(DEFAULT_BASE_URL, &good).is_ok());
    }
    let trimmed = ChkszClient::new(DEFAULT_BASE_URL, " \t secret-key \r\n").unwrap();
    assert_eq!(trimmed.api_key, "secret-key");
    for bad in [
        "".to_owned(),
        " \r\n\t".into(),
        "k".repeat(257),
        "secret key".into(),
        "secret\tkey".into(),
        "secret\0key".into(),
        "secret\u{7f}key".into(),
        "中文密钥".into(),
    ] {
        let error = ChkszClient::new(DEFAULT_BASE_URL, &bad).err().unwrap();
        assert_eq!(error.code, ErrorCode::LoadFailed);
        if !bad.is_empty() {
            assert!(!error.message.contains(&bad));
        }
    }
}

#[tokio::test]
async fn 各平台请求形状与成功解析符合旧版实现() {
    let upstream = Upstream::start().await;
    let http = outbound();
    let key = "secret+key/&?=*~";
    for (platform, id, quality, path, parameter, value, body, url, actual) in [
        (
            "wy",
            "1315196858",
            Quality::Flac,
            "/api/163_music",
            "level",
            "lossless",
            r#"{"code":200,"data":{"url":"https://audio.invalid/wy.mp3","level":"exhigh"}}"#,
            "https://audio.invalid/wy.mp3",
            Some(Quality::K320),
        ),
        (
            "wy",
            "1",
            Quality::K192,
            "/api/163_music",
            "level",
            "standard",
            r#"{"code":200,"data":{"url":"https://audio.invalid/wy.mp3"}}"#,
            "https://audio.invalid/wy.mp3",
            Some(Quality::K128),
        ),
        (
            "tx",
            "0039MnYb0qxYhV",
            Quality::Flac24bit,
            "/api/qq_music",
            "size",
            "hires",
            r#"{"code":200,"url":"https://audio.invalid/tx.flac","bitrate":"hires"}"#,
            "https://audio.invalid/tx.flac",
            None,
        ),
        (
            "kg",
            "48c685f679ffc7cf08b8a8341ca9db44",
            Quality::K320,
            "/api/kugou_music",
            "size",
            "320k",
            r#"{"code":"200","url":"https://audio.invalid/kg.mp3","bitrate":"320k"}"#,
            "https://audio.invalid/kg.mp3",
            None,
        ),
        (
            "tx",
            "mid",
            Quality::Master,
            "/api/qq_music",
            "size",
            "master",
            r#"{"code":200,"url":"http://audio.invalid/master.flac"}"#,
            "http://audio.invalid/master.flac",
            None,
        ),
    ] {
        upstream.respond(200, body, None);
        let client = ChkszClient::new(format!("{}/prefix///", upstream.base_url), key).unwrap();
        let result = resolve(&client, &http, &request(platform, id, quality))
            .await
            .unwrap();
        assert_eq!(result.url, url);
        assert_eq!(result.quality, actual);
        let seen = upstream.last_url();
        assert_eq!(seen.path(), format!("/prefix{path}"));
        let query: HashMap<_, _> = seen.query_pairs().into_owned().collect();
        assert_eq!(query.len(), 4);
        assert_eq!(query["apikey"], key);
        assert_eq!(query["type"], "json");
        assert_eq!(query[parameter], value);
        let id_parameter = if platform == "tx" { "mid" } else { "id" };
        let expected_id = if platform == "kg" {
            id.to_ascii_uppercase()
        } else {
            id.into()
        };
        assert_eq!(query[id_parameter], expected_id);
        assert!(
            seen.query()
                .unwrap()
                .starts_with("apikey=secret%2Bkey%2F%26%3F%3D%2A~&")
        );
    }
    assert_eq!(upstream.calls(), 5);
}

#[tokio::test]
async fn 全部协议音质按旧版档次映射而不额外重试() {
    let upstream = Upstream::start().await;
    let http = outbound();
    let client = ChkszClient::new(&upstream.base_url, "secret-key").unwrap();
    for platform in ["wy", "tx", "kg"] {
        for (quality, level, size, actual) in [
            (Quality::K128, "standard", "128k", None),
            (Quality::K192, "standard", "128k", Some(Quality::K128)),
            (Quality::K320, "exhigh", "320k", None),
            (Quality::Flac, "lossless", "flac", None),
            (Quality::Flac24bit, "hires", "hires", None),
            (Quality::Master, "jymaster", "master", None),
            (Quality::Atmos, "jymaster", "master", Some(Quality::Master)),
            (
                Quality::AtmosPlus,
                "jymaster",
                "master",
                Some(Quality::Master),
            ),
            (Quality::Dolby, "jymaster", "master", Some(Quality::Master)),
        ] {
            let result = resolve(&client, &http, &request(platform, "123", quality))
                .await
                .unwrap();
            assert_eq!(result.quality, actual);
            let seen = upstream.last_url();
            let query: HashMap<_, _> = seen.query_pairs().into_owned().collect();
            let parameter = if platform == "wy" { "level" } else { "size" };
            assert_eq!(
                query[parameter],
                if platform == "wy" { level } else { size }
            );
        }
    }
    assert_eq!(upstream.calls(), 27);
    assert_eq!(
        serde_json::from_str::<Quality>(r#""hires""#).unwrap(),
        Quality::Flac24bit
    );
}

#[tokio::test]
async fn 网易云优先嵌套地址并归一实际level() {
    let upstream = Upstream::start().await;
    let http = outbound();
    let client = ChkszClient::new(&upstream.base_url, "secret-key").unwrap();
    for (level, actual) in [
        ("standard", Some(Quality::K128)),
        ("higher", Some(Quality::K192)),
        ("exhigh", Some(Quality::K320)),
        ("lossless", None),
        (" HIRES ", None),
        ("jymaster", None),
        ("unknown", None),
    ] {
        upstream.respond(
            200,
            json!({
                "code": 200,
                "url": "https://audio.invalid/top.mp3",
                "level": "standard",
                "data": {"url": "  https://audio.invalid/nested.flac  ", "level": level}
            })
            .to_string(),
            None,
        );
        let result = resolve(&client, &http, &request("wy", "123", Quality::Flac))
            .await
            .unwrap();
        assert_eq!(result.url, "https://audio.invalid/nested.flac");
        assert_eq!(result.quality, actual);
    }
    for body in [
        r#"{"url":"https://audio.invalid/top.flac"}"#,
        r#"{"url":"https://audio.invalid/top.flac","data":null}"#,
    ] {
        upstream.respond(200, body, None);
        let result = resolve(&client, &http, &request("wy", "123", Quality::Flac))
            .await
            .unwrap();
        assert_eq!(result.url, "https://audio.invalid/top.flac");
        assert_eq!(result.quality, None);
    }
}

#[tokio::test]
async fn 企鹅音乐和酷狗按码率归一实际音质() {
    let upstream = Upstream::start().await;
    let http = outbound();
    let client = ChkszClient::new(&upstream.base_url, "secret-key").unwrap();
    for platform in ["tx", "kg"] {
        for (bitrate, actual) in [
            (json!("128k"), Some(Quality::K128)),
            (json!("320k"), Some(Quality::K320)),
            (json!("flac"), None),
            (json!(" HIRES "), None),
            (json!("master"), None),
            (json!("128"), Some(Quality::K128)),
            (json!("192k"), Some(Quality::K192)),
            (json!(" 192 "), Some(Quality::K192)),
            (json!("320"), Some(Quality::K320)),
            (json!(128), Some(Quality::K128)),
            (json!(192), Some(Quality::K192)),
            (json!(320), Some(Quality::K320)),
            (json!("unknown"), None),
            (Value::Null, None),
        ] {
            upstream.respond(
                200,
                json!({
                    "code": 200, "url": "https://audio.invalid/song.flac", "bitrate": bitrate,
                    "data": {"url": "https://audio.invalid/ignored.mp3", "level": "standard"}
                })
                .to_string(),
                None,
            );
            let result = resolve(&client, &http, &request(platform, "123", Quality::Flac))
                .await
                .unwrap();
            assert_eq!(result.url, "https://audio.invalid/song.flac");
            assert_eq!(result.quality, actual);
        }
    }
}

#[tokio::test]
async fn 可选字段坏类型与额外data不误杀有效地址() {
    let upstream = Upstream::start().await;
    let http = outbound();
    let client = ChkszClient::new(&upstream.base_url, "secret-key").unwrap();
    for platform in ["tx", "kg"] {
        // 原严格结构体拒绝的响应改为兼容回归；只有采用的 URL 必须检查类型。
        for body in [
            r#"{"url":"https://audio.invalid/a.mp3","bitrate":320}"#,
            r#"{"url":"https://audio.invalid/a.mp3","level":1}"#,
            r#"{"url":"https://audio.invalid/a.mp3","data":[]}"#,
            r#"{"url":"https://audio.invalid/a.mp3","data":{"url":false}}"#,
            r#"{"url":"https://audio.invalid/a.mp3","data":{"level":123}}"#,
            r#"{"url":"https://audio.invalid/a.mp3","data":"附加信息"}"#,
            r#"{"url":"https://audio.invalid/a.mp3","data":false,"bitrate":{}}"#,
        ] {
            upstream.respond(200, body, None);
            let result = resolve(&client, &http, &request(platform, "123", Quality::K320))
                .await
                .unwrap();
            assert_eq!(result.url, "https://audio.invalid/a.mp3");
            assert_eq!(result.quality, None);
        }
        for body in [
            r#"{"data":{"url":"https://audio.invalid/a.mp3","bitrate":192}}"#,
            r#"{"url":null,"data":{"url":"https://audio.invalid/a.mp3","bitrate":"192k"}}"#,
        ] {
            upstream.respond(200, body, None);
            let result = resolve(&client, &http, &request(platform, "123", Quality::K320))
                .await
                .unwrap();
            assert_eq!(result.url, "https://audio.invalid/a.mp3");
            assert_eq!(result.quality, Some(Quality::K192));
        }
    }
    for body in [
        r#"{"url":"https://audio.invalid/a.mp3","level":"higher","data":[]}"#,
        r#"{"url":"https://audio.invalid/a.mp3","level":"higher","data":123}"#,
        r#"{"url":"https://audio.invalid/a.mp3","level":"higher","data":"附加信息"}"#,
    ] {
        upstream.respond(200, body, None);
        let result = resolve(&client, &http, &request("wy", "123", Quality::K320))
            .await
            .unwrap();
        assert_eq!(result.url, "https://audio.invalid/a.mp3");
        assert_eq!(result.quality, Some(Quality::K192));
    }
    for body in [
        r#"{"url":"https://audio.invalid/a.mp3","level":1,"bitrate":320}"#,
        r#"{"data":{"url":"https://audio.invalid/a.mp3","level":{}}}"#,
    ] {
        upstream.respond(200, body, None);
        let result = resolve(&client, &http, &request("wy", "123", Quality::K320))
            .await
            .unwrap();
        assert_eq!(result.quality, None);
    }
}

#[tokio::test]
async fn 被采用的坏类型url不得降成无地址或绕过校验() {
    let upstream = Upstream::start().await;
    let http = outbound();
    let client = ChkszClient::new(&upstream.base_url, "secret-key").unwrap();
    for platform in ["wy", "tx", "kg"] {
        for url in [json!(false), json!(123), json!({}), json!([])] {
            upstream.respond(200, json!({"data": {"url": url}}).to_string(), None);
            let error = resolve(&client, &http, &request(platform, "123", Quality::K320))
                .await
                .unwrap_err();
            assert_error(&error, ErrorCode::InvalidResponse, "secret-key");
        }
    }
    for platform in ["tx", "kg"] {
        upstream.respond(
            200,
            r#"{"url":false,"data":{"url":"https://audio.invalid/a.mp3"}}"#,
            None,
        );
        let error = resolve(&client, &http, &request(platform, "123", Quality::K320))
            .await
            .unwrap_err();
        assert_error(&error, ErrorCode::InvalidResponse, "secret-key");
    }
}

#[tokio::test]
async fn 上游超档声明钳位请求档且网易云音效档合理归一() {
    let upstream = Upstream::start().await;
    let http = outbound();
    let client = ChkszClient::new(&upstream.base_url, "secret-key").unwrap();
    for requested in [
        Quality::K128,
        Quality::K192,
        Quality::K320,
        Quality::Flac,
        Quality::Flac24bit,
        Quality::Master,
    ] {
        for (level, declared) in [
            ("higher", Quality::K192),
            ("lossless", Quality::Flac),
            ("hires", Quality::Flac24bit),
            ("jymaster", Quality::Master),
            ("sky", Quality::Master),
            (" JYEFFECT ", Quality::Master),
        ] {
            upstream.respond(
                200,
                json!({"data": {"url": "https://audio.invalid/a.flac", "level": level}})
                    .to_string(),
                None,
            );
            let actual = if declared.rank() > requested.rank() {
                requested
            } else {
                declared
            };
            let result = resolve(&client, &http, &request("wy", "123", requested))
                .await
                .unwrap();
            assert_eq!(result.quality, (actual != requested).then_some(actual));
            assert!(result.quality.unwrap_or(requested).rank() <= requested.rank());
        }
    }
    for platform in ["tx", "kg"] {
        for bitrate in [json!(320), json!("flac"), json!("hires"), json!("master")] {
            upstream.respond(
                200,
                json!({"url": "https://audio.invalid/a.flac", "bitrate": bitrate}).to_string(),
                None,
            );
            let result = resolve(&client, &http, &request(platform, "123", Quality::K128))
                .await
                .unwrap();
            assert_eq!(result.quality, None);
        }
    }
}

#[tokio::test]
async fn 失败告警仅含平台请求音质与固定类别或状态码() {
    let upstream = Upstream::start().await;
    let http = outbound();
    let key = "private-fixture-key";
    let body_marker = "不能出现的上游正文";
    let url = "https://audio.invalid/private-fixture.mp3";
    for (status, body, category) in [
        (401, format!("{key} {body_marker} {url}"), "http_status=401"),
        (502, format!("{key} {body_marker} {url}"), "http_status=502"),
        (
            200,
            json!({"code":401,"msg":key,"body":body_marker}).to_string(),
            "biz_code=401",
        ),
        (
            200,
            json!({"code":429,"msg":key}).to_string(),
            "biz_code=429",
        ),
        (
            200,
            format!("<html>{key} {body_marker}</html>"),
            "invalid_json",
        ),
        (
            200,
            json!({"url":false,"msg":key}).to_string(),
            "invalid_response",
        ),
        (200, json!({"url":" ","msg":key}).to_string(), "empty_url"),
        (
            200,
            json!({"url":format!("{url}?apikey={key}")}).to_string(),
            "key_leak",
        ),
    ] {
        upstream.respond(status, body, None);
        let client = ChkszClient::new(&upstream.base_url, key).unwrap();
        let request = request("tx", "123", Quality::K320);
        let error = client
            .resolve_inner(&request, |request| http.execute(request))
            .await
            .err()
            .unwrap();
        assert_eq!(
            error.warning(&request),
            format!("ChKSz 取链失败 platform=tx quality=320k {category}")
        );
        for text in [&error.warning(&request), &error.error.message] {
            for private in [key, body_marker, url, upstream.base_url.as_str(), "apikey"] {
                assert!(!text.contains(private));
            }
        }
    }
    let client = ChkszClient::new(&upstream.base_url, key).unwrap();
    for (error, category) in [
        (OutboundError::PrivateAddress, "private_address"),
        (OutboundError::Timeout, "timeout"),
        (
            OutboundError::Dns(std::io::Error::other(format!("{key} {url}"))),
            "dns",
        ),
        (
            OutboundError::Transport(std::io::Error::other(format!("{key} {url}"))),
            "transport",
        ),
        (OutboundError::BodyTooLarge(16), "body_too_large"),
    ] {
        let request = request("kg", "123", Quality::Flac);
        let error = client
            .resolve_inner(&request, |_| async move { Err(error) })
            .await
            .err()
            .unwrap();
        assert_eq!(
            error.warning(&request),
            format!("ChKSz 取链失败 platform=kg quality=flac {category}")
        );
        assert!(!error.error.message.contains(key));
        assert!(!error.error.message.contains(url));
    }
    let request = request(&format!("{url}?apikey={key}"), "123", Quality::K320);
    let error = client
        .resolve_inner(&request, |_| async {
            panic!("不支持的平台不应出站")
        })
        .await
        .err()
        .unwrap();
    assert_eq!(
        error.warning(&request),
        "ChKSz 取链失败 platform=unsupported quality=320k not_found"
    );
}

#[tokio::test]
async fn 成功业务码兼容数字字符串缺失与不可识别值() {
    let upstream = Upstream::start().await;
    let http = outbound();
    let client = ChkszClient::new(&upstream.base_url, "secret-key").unwrap();
    for body in [
        r#"{"code":200,"url":"https://audio.invalid/song.mp3"}"#,
        r#"{"code":" 200 ","url":"https://audio.invalid/song.mp3"}"#,
        r#"{"url":"https://audio.invalid/song.mp3"}"#,
        r#"{"code":200.0,"url":"https://audio.invalid/song.mp3"}"#,
        r#"{"code":"unknown","url":"https://audio.invalid/song.mp3"}"#,
        r#"{"code":false,"url":"https://audio.invalid/song.mp3","newField":true}"#,
    ] {
        upstream.respond(200, body, None);
        let result = resolve(&client, &http, &request("tx", "123", Quality::K320))
            .await
            .unwrap();
        assert_eq!(result.url, "https://audio.invalid/song.mp3");
    }
}

#[tokio::test]
async fn 上游状态和业务失败码映射为稳定协议错误() {
    let upstream = Upstream::start().await;
    let http = outbound();
    for (status, body, expected, wait) in [
        (
            401,
            r#"{"code":429,"msg":"secret-key"}"#,
            ErrorCode::Auth,
            None,
        ),
        (
            403,
            r#"{"code":401}"#,
            ErrorCode::RateLimited,
            Some(300_000),
        ),
        (
            429,
            r#"{"code":200}"#,
            ErrorCode::RateLimited,
            Some(300_000),
        ),
        (400, r#"{"code":400}"#, ErrorCode::NoQuality, None),
        (404, r#"{"code":404}"#, ErrorCode::NoQuality, None),
        (502, r#"{"code":401}"#, ErrorCode::Upstream, None),
        (503, "不是 JSON", ErrorCode::Upstream, None),
        (
            201,
            r#"{"code":200,"url":"https://audio.invalid/a.mp3"}"#,
            ErrorCode::Upstream,
            None,
        ),
        (204, "", ErrorCode::Upstream, None),
        (
            200,
            r#"{"code":401,"url":false,"msg":"secret-key"}"#,
            ErrorCode::Auth,
            None,
        ),
        (
            200,
            r#"{"code":" 403 "}"#,
            ErrorCode::RateLimited,
            Some(300_000),
        ),
        (
            200,
            r#"{"code":429}"#,
            ErrorCode::RateLimited,
            Some(300_000),
        ),
        (200, r#"{"code":400}"#, ErrorCode::NoQuality, None),
        (200, r#"{"code":"404"}"#, ErrorCode::NoQuality, None),
        (200, r#"{"code":500}"#, ErrorCode::Upstream, None),
        (200, r#"{"code":null}"#, ErrorCode::Upstream, None),
    ] {
        upstream.respond(status, body, None);
        let clock = FakeClock::new();
        let client = clock.client(&upstream, "secret-key");
        let error = resolve(&client, &http, &request("tx", "123", Quality::K320))
            .await
            .unwrap_err();
        assert_error(&error, expected, "secret-key");
        assert_eq!(error.retry_after_ms, wait);
    }
}

#[tokio::test]
async fn 无地址只否定这首曲目当前音质() {
    let upstream = Upstream::start().await;
    let http = outbound();
    let client = ChkszClient::new(&upstream.base_url, "secret-key").unwrap();
    for body in [
        r#"{"code":200,"data":{"url":null}}"#,
        r#"{"code":200,"url":null}"#,
        r#"{"code":200,"url":"  "}"#,
        r#"{"code":200,"url":"https://audio.invalid/a.mp3","data":{}}"#,
        r#"{"code":200}"#,
        "{}",
        "null",
    ] {
        upstream.respond(200, body, None);
        let error = resolve(&client, &http, &request("wy", "123", Quality::Flac))
            .await
            .unwrap_err();
        assert_error(&error, ErrorCode::NoQuality, "secret-key");
    }
    assert_eq!(upstream.calls(), 7, "无地址不触发凭据暂停或自行降档");
}

#[tokio::test]
async fn 错误字段类型与地址格式均返回invalid_response() {
    let upstream = Upstream::start().await;
    let http = outbound();
    let client = ChkszClient::new(&upstream.base_url, "secret-key").unwrap();
    for body in [
        "<html>",
        "{",
        "[]",
        "123",
        r#""text""#,
        r#"{"url":123}"#,
        r#"{"url":{}}"#,
        r#"{"url":"file:///etc/passwd"}"#,
        r#"{"url":"ftp://audio.invalid/a.mp3"}"#,
        r#"{"url":"https://audio.invalid/a%"}"#,
        r#"{"url":"https://audio.invalid/a%0"}"#,
        r#"{"url":"https://audio.invalid/a%xy.mp3"}"#,
        r#"{"url":"/relative.mp3"}"#,
        r#"{"url":"http://"}"#,
        r#"{"url":"https://:123/a.mp3"}"#,
        r#"{"url":"https://audio.invalid/a b.mp3"}"#,
        r#"{"url":"https://audio.invalid/a\nb.mp3"}"#,
        r#"{"url":"https://audio.invalid/a\\b.mp3"}"#,
    ] {
        upstream.respond(200, body, None);
        let error = resolve(&client, &http, &request("tx", "123", Quality::K320))
            .await
            .unwrap_err();
        assert_error(&error, ErrorCode::InvalidResponse, "secret-key");
    }
    upstream.respond(
        200,
        r#"{"url":"https://audio.invalid/a%20b.mp3?token=%2B%25"}"#,
        None,
    );
    assert!(
        resolve(&client, &http, &request("tx", "123", Quality::K320))
            .await
            .is_ok()
    );
    upstream.respond(
        200,
        json!({"url": format!("https://audio.invalid/{}", "a".repeat(2048))}).to_string(),
        None,
    );
    let error = resolve(&client, &http, &request("tx", "123", Quality::K320))
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidResponse);
}

#[tokio::test]
async fn 响应大小上限允许边界并拒绝超限正文() {
    let upstream = Upstream::start().await;
    let http = outbound();
    let client = ChkszClient::new(&upstream.base_url, "secret-key").unwrap();
    let json = br#"{"url":"https://audio.invalid/song.mp3"}"#;
    let mut body = vec![b' '; MAX_RESPONSE_BYTES];
    body[..json.len()].copy_from_slice(json);
    upstream.respond(200, &body, None);
    assert!(
        resolve(&client, &http, &request("tx", "123", Quality::K320))
            .await
            .is_ok()
    );
    body.push(b' ');
    upstream.respond(200, &body, None);
    let error = resolve(&client, &http, &request("tx", "123", Quality::K320))
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidResponse);
}

#[tokio::test]
async fn 开发库响应体大小限制同样映射为invalid_response() {
    let upstream = Upstream::start().await;
    let http = OutboundClient::new(&NetworkConfig {
        allow_private: true,
        max_body_bytes: 16,
        ..NetworkConfig::default()
    })
    .unwrap();
    let client = ChkszClient::new(&upstream.base_url, "secret-key").unwrap();
    let error = resolve(&client, &http, &request("tx", "123", Quality::K320))
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidResponse);
}

#[tokio::test]
async fn 返回地址携带原文转义或短查询密钥均被拒绝() {
    let upstream = Upstream::start().await;
    let http = outbound();
    for (key, url) in [
        (
            "secret-key",
            "https://audio.invalid/a.mp3?apikey=secret-key",
        ),
        ("secret-key", "https://audio.invalid/secret-key/a.mp3"),
        ("secret-key", "https://secret-key.invalid/a.mp3"),
        ("secret-key", "https://audio.invalid/a.mp3#secret-key"),
        (
            "secret*~+?&=",
            "https://audio.invalid/secret%2A~%2B%3F%26%3D/a.mp3",
        ),
        (
            "secret*~+?&=",
            "https://audio.invalid/a.mp3?token=secret%2a~%2b%3f%26%3d",
        ),
        ("k", "https://audio.invalid/k/a.mp3?sign=k"),
        ("k", "https://audio.invalid/a.mp3?token=%6b"),
        ("ab", "https://audio.invalid/a.mp3?other=1&token=x&token=ab"),
    ] {
        upstream.respond(200, json!({"code": 200, "url": url}).to_string(), None);
        let client = ChkszClient::new(&upstream.base_url, key).unwrap();
        let error = resolve(&client, &http, &request("tx", "123", Quality::K320))
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidResponse);
        assert!(!error.message.contains("secret-key"));
        assert!(!error.message.contains("secret*~+?&="));
    }
    for key in ["g", "k"] {
        upstream.respond(
            200,
            r#"{"url":"https://kg.invalid/k/song.mp3?sign=other"}"#,
            None,
        );
        let client = ChkszClient::new(&upstream.base_url, key).unwrap();
        assert!(
            resolve(&client, &http, &request("kg", "123", Quality::K320))
                .await
                .is_ok()
        );
    }
}

#[tokio::test]
async fn 认证失败暂停十分钟且重复调用不续期() {
    let upstream = Upstream::start().await;
    let http = outbound();
    let clock = FakeClock::new();
    let client = clock.client(&upstream, "secret-key");
    upstream.respond(401, r#"{"code":401}"#, None);
    let error = resolve(&client, &http, &request("wy", "123", Quality::K320))
        .await
        .unwrap_err();
    assert_error(&error, ErrorCode::Auth, "secret-key");
    assert_eq!(upstream.calls(), 1);
    upstream.respond(
        200,
        r#"{"url":"https://audio.invalid/recovered.mp3"}"#,
        None,
    );
    clock.advance(599_999);
    let error = resolve(&client, &http, &request("tx", "other", Quality::Flac))
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Auth);
    assert_eq!(upstream.calls(), 1);
    clock.advance(1);
    assert!(
        resolve(&client, &http, &request("kg", "123", Quality::K320))
            .await
            .is_ok()
    );
    assert_eq!(upstream.calls(), 2);
}

#[tokio::test]
async fn 默认限流暂停五分钟并报告剩余毫秒() {
    let upstream = Upstream::start().await;
    let http = outbound();
    for status in [403, 429] {
        let clock = FakeClock::new();
        let client = clock.client(&upstream, "secret-key");
        let initial = upstream.calls();
        upstream.respond(status, "{}", None);
        let error = resolve(&client, &http, &request("tx", "123", Quality::K320))
            .await
            .unwrap_err();
        assert_error(&error, ErrorCode::RateLimited, "secret-key");
        assert_eq!(error.retry_after_ms, Some(300_000));
        upstream.respond(
            200,
            r#"{"url":"https://audio.invalid/recovered.mp3"}"#,
            None,
        );
        clock.advance(120_000);
        let error = resolve(&client, &http, &request("tx", "456", Quality::K320))
            .await
            .unwrap_err();
        assert_eq!(error.retry_after_ms, Some(180_000));
        clock.advance(179_999);
        let error = resolve(&client, &http, &request("tx", "456", Quality::K320))
            .await
            .unwrap_err();
        assert_eq!(error.retry_after_ms, Some(1));
        assert_eq!(upstream.calls(), initial + 1);
        clock.advance(1);
        assert!(
            resolve(&client, &http, &request("tx", "456", Quality::K320))
                .await
                .is_ok()
        );
        assert_eq!(upstream.calls(), initial + 2);
    }
}

#[tokio::test]
async fn 限流等待头秒数日期无效值与一小时封顶均遵循旧版规则() {
    let upstream = Upstream::start().await;
    let http = outbound();
    let wall = FakeClock::new().wall;
    let future = httpdate::fmt_http_date(wall + Duration::from_secs(40));
    let distant = httpdate::fmt_http_date(wall + Duration::from_secs(7_200));
    let past = httpdate::fmt_http_date(wall - Duration::from_secs(1));
    for (retry, milliseconds) in [
        (None, 300_000),
        (Some("30"), 30_000),
        (Some(" +12 "), 12_000),
        (Some("3601"), 3_600_000),
        (Some("0"), 300_000),
        (Some("-1"), 300_000),
        (Some("bad"), 300_000),
        (Some("9223372036854775808"), 300_000),
        (Some(future.as_str()), 40_000),
        (Some(distant.as_str()), 3_600_000),
        (Some(past.as_str()), 300_000),
    ] {
        let clock = FakeClock::new();
        let client = clock.client(&upstream, "secret-key");
        let initial = upstream.calls();
        // HTTP 200 的限流业务码也必须采用响应头里的 Retry-After。
        upstream.respond(200, r#"{"code":"429"}"#, retry);
        let error = resolve(&client, &http, &request("tx", "123", Quality::K320))
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::RateLimited);
        assert_eq!(error.retry_after_ms, Some(milliseconds));
        clock.advance(milliseconds - 1);
        let error = resolve(&client, &http, &request("tx", "123", Quality::K320))
            .await
            .unwrap_err();
        assert_eq!(error.retry_after_ms, Some(1));
        assert_eq!(upstream.calls(), initial + 1);
        upstream.respond(
            200,
            r#"{"url":"https://audio.invalid/recovered.mp3"}"#,
            None,
        );
        clock.advance(1);
        assert!(
            resolve(&client, &http, &request("tx", "123", Quality::K320))
                .await
                .is_ok()
        );
        assert_eq!(upstream.calls(), initial + 2);
    }
}

#[test]
fn 额度重置时刻按北京时间零点计算() {
    // 2023-11-14T22:13:20Z = 北京时间 11-15 06:13:20，距零点 64000 秒。
    let wall = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    assert_eq!(until_quota_reset(wall), Duration::from_secs(64_000));
    // 北京时间 23:59:59 只剩 1 秒；恰好零点视为新一天开始，等满一天。
    assert_eq!(
        until_quota_reset(wall + Duration::from_secs(63_999)),
        Duration::from_secs(1)
    );
    assert_eq!(
        until_quota_reset(wall + Duration::from_secs(64_000)),
        Duration::from_secs(86_400)
    );
    assert_eq!(
        until_quota_reset(UNIX_EPOCH - Duration::from_secs(1)),
        Duration::from_secs(57_600)
    );
}

#[tokio::test]
async fn 额度用尽暂停到北京时间零点且受一小时上限() {
    let upstream = Upstream::start().await;
    let http = outbound();
    // (提前推进的毫秒, 状态码, 正文, Retry-After, 期望暂停毫秒)
    for (advance, status, body, retry, wait) in [
        // 06:13:20 距零点远超一小时，按上限一小时后再试。
        (
            0,
            402,
            r#"{"code":402,"msg":"secret-key"}"#,
            None,
            3_600_000,
        ),
        // HTTP 200 的业务码 402 同样处理。
        (0, 200, r#"{"code":"402"}"#, None, 3_600_000),
        // 北京时间 23:50:00 只暂停到零点。
        (63_400_000, 402, "{}", None, 600_000),
        // 上游给出 Retry-After 时以它为准。
        (0, 402, "{}", Some("30"), 30_000),
    ] {
        let clock = FakeClock::new();
        clock.advance(advance);
        let client = clock.client(&upstream, "secret-key");
        let initial = upstream.calls();
        upstream.respond(status, body, retry);
        let first = request("wy", "123", Quality::K320);
        let error = client
            .resolve_inner(&first, |request| http.execute(request))
            .await
            .err()
            .unwrap();
        assert_error(&error.error, ErrorCode::RateLimited, "secret-key");
        assert_eq!(error.error.reason.as_deref(), Some(reason::QUOTA_EXHAUSTED));
        assert_eq!(error.error.retry_after_ms, Some(wait));
        assert_eq!(
            error.warning(&first),
            format!(
                "ChKSz 取链失败 platform=wy quality=320k {}",
                if status == 402 {
                    "http_status=402"
                } else {
                    "biz_code=402"
                }
            )
        );
        upstream.respond(
            200,
            r#"{"url":"https://audio.invalid/recovered.mp3"}"#,
            None,
        );
        // 暂停期间所有平台都不出站，并持续报告额度用尽与剩余时长。
        clock.advance(wait - 1);
        let error = client
            .resolve_inner(&request("tx", "456", Quality::Flac), |request| {
                http.execute(request)
            })
            .await
            .err()
            .unwrap();
        assert_eq!(error.error.code, ErrorCode::RateLimited);
        assert_eq!(error.error.reason.as_deref(), Some(reason::QUOTA_EXHAUSTED));
        assert_eq!(error.error.retry_after_ms, Some(1));
        assert!(
            error
                .warning(&request("tx", "456", Quality::Flac))
                .ends_with(" quota_exhausted")
        );
        assert_eq!(upstream.calls(), initial + 1);
        clock.advance(1);
        assert!(
            resolve(&client, &http, &request("tx", "456", Quality::Flac))
                .await
                .is_ok()
        );
        assert_eq!(upstream.calls(), initial + 2);
    }
}

#[tokio::test]
async fn 服务暂停或熔断标注细分原因且不暂停实例() {
    let upstream = Upstream::start().await;
    let http = outbound();
    let client = ChkszClient::new(&upstream.base_url, "secret-key").unwrap();
    for (status, body) in [
        (
            503,
            r#"{"code":503,"msg":"上游连续失败，链路正在熔断恢复"}"#,
        ),
        (503, "不是 JSON"),
        (200, r#"{"code":503}"#),
    ] {
        upstream.respond(status, body, None);
        let error = resolve(&client, &http, &request("tx", "123", Quality::K320))
            .await
            .unwrap_err();
        assert_error(&error, ErrorCode::Upstream, "secret-key");
        assert_eq!(error.reason.as_deref(), Some(reason::SERVICE_UNAVAILABLE));
        assert_eq!(error.retry_after_ms, None);
        // 熔断常只影响单个平台，其它平台的下一次取链照常出站。
        upstream.respond(
            200,
            r#"{"code":200,"data":{"url":"https://audio.invalid/wy.mp3"}}"#,
            None,
        );
        assert!(
            resolve(&client, &http, &request("wy", "123", Quality::K320))
                .await
                .is_ok()
        );
    }
    assert_eq!(upstream.calls(), 6);
    // 其它服务端故障保持原有的无细分原因上游错误。
    upstream.respond(502, "{}", None);
    let error = resolve(&client, &http, &request("tx", "123", Quality::K320))
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Upstream);
    assert_eq!(error.reason, None);
}

#[tokio::test]
async fn 更换密钥立即恢复且实例暂停互不影响() {
    let upstream = Upstream::start().await;
    let http = outbound();
    let clock = FakeClock::new();
    let old = clock.client(&upstream, "old-secret-key");
    upstream.respond(401, "{}", None);
    assert_eq!(
        resolve(&old, &http, &request("wy", "123", Quality::K320))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Auth
    );
    upstream.respond(
        200,
        r#"{"url":"https://audio.invalid/recovered.mp3"}"#,
        None,
    );
    let new = clock.client(&upstream, "new-secret-key");
    assert!(
        resolve(&new, &http, &request("wy", "123", Quality::K320))
            .await
            .is_ok()
    );
    assert_eq!(
        resolve(&old, &http, &request("wy", "123", Quality::K320))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Auth
    );
    assert_eq!(upstream.calls(), 2);
}

#[tokio::test]
async fn 不支持的平台与非法曲目键不发出站请求() {
    let upstream = Upstream::start().await;
    let http = outbound();
    let client = ChkszClient::new(&upstream.base_url, "secret-key").unwrap();
    for (platform, key) in [
        ("kw", "1"),
        ("mg", "1"),
        ("", "1"),
        ("wy", ""),
        ("tx", "."),
        ("kg", "has space"),
    ] {
        let error = resolve(&client, &http, &request(platform, key, Quality::K320))
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
    }
    assert_eq!(upstream.calls(), 0);
}

#[tokio::test]
async fn 开发库拒绝私网与网络故障不会泄露凭据() {
    let upstream = Upstream::start().await;
    let client = ChkszClient::new(&upstream.base_url, "secret-key").unwrap();
    let private_denied = OutboundClient::new(&NetworkConfig::default()).unwrap();
    let error = resolve(
        &client,
        &private_denied,
        &request("tx", "123", Quality::K320),
    )
    .await
    .unwrap_err();
    assert_error(&error, ErrorCode::Upstream, "secret-key");
    // 私网拦截单独标注白名单细分原因，宿主测试诊断据此提示 fake-ip 等 DNS 问题。
    assert_eq!(error.reason.as_deref(), Some(reason::PRIVATE_ADDRESS));
    assert_eq!(upstream.calls(), 0);
    assert!(
        resolve(&client, &outbound(), &request("tx", "123", Quality::K320))
            .await
            .is_ok()
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let client = ChkszClient::new(closed, "secret-key").unwrap();
    let error = resolve(&client, &outbound(), &request("tx", "123", Quality::K320))
        .await
        .unwrap_err();
    assert_error(&error, ErrorCode::Upstream, "secret-key");
    assert_eq!(error.reason, None);
    let client = ChkszClient::new("不是有效基址", "secret-key").unwrap();
    let error = resolve(&client, &outbound(), &request("tx", "123", Quality::K320))
        .await
        .unwrap_err();
    assert_error(&error, ErrorCode::Upstream, "secret-key");
}

#[tokio::test]
async fn 无地址不合法响应与服务故障不触发凭据暂停() {
    let upstream = Upstream::start().await;
    let http = outbound();
    let client = ChkszClient::new(&upstream.base_url, "secret-key").unwrap();
    for (status, body, code) in [
        (200, "{}", ErrorCode::NoQuality),
        (200, "<html>", ErrorCode::InvalidResponse),
        (502, "{}", ErrorCode::Upstream),
    ] {
        upstream.respond(status, body, None);
        assert_eq!(
            resolve(&client, &http, &request("tx", "123", Quality::K320))
                .await
                .unwrap_err()
                .code,
            code
        );
        upstream.respond(
            200,
            r#"{"url":"https://audio.invalid/recovered.mp3"}"#,
            None,
        );
        assert!(
            resolve(&client, &http, &request("tx", "123", Quality::K320))
                .await
                .is_ok()
        );
    }
    assert_eq!(upstream.calls(), 6);
}
