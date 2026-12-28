//! 无公网测试：真实 SDK、QuickJS 和 HTTP 桥，只替换测试环境的目标地址。

mod catalog;
mod lifecycle;
mod media;

use super::*;
use axum::{
    Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, Response, StatusCode},
    routing::any,
};
use lxsc_jsrt::{JsError, JsException};
use lxsc_plugin_sdk::{
    OutboundClient,
    proto::{Manifest, NetworkConfig, Quality},
};
use std::{
    collections::VecDeque,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::{
    net::TcpListener,
    sync::mpsc,
    task::JoinHandle,
    time::{sleep, timeout},
};

struct Reply {
    target: String,
    status: StatusCode,
    body: Vec<u8>,
    headers: Vec<(String, String)>,
    delay: Duration,
    barrier: Option<Arc<tokio::sync::Barrier>>,
}
impl Reply {
    fn text(target: &str, body: impl Into<Vec<u8>>) -> Self {
        Self {
            target: target.into(),
            status: StatusCode::OK,
            body: body.into(),
            headers: vec![],
            delay: Duration::ZERO,
            barrier: None,
        }
    }
    fn json(target: &str, body: Value) -> Self {
        Self::text(target, serde_json::to_vec(&body).unwrap())
    }
    fn delayed(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
    fn error(mut self, status: StatusCode, retry: Option<&str>) -> Self {
        self.status = status;
        if let Some(retry) = retry {
            self.headers.push(("retry-after".into(), retry.into()));
        }
        self
    }
}

type ObservedRequests = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

#[derive(Clone)]
struct HttpState {
    replies: Arc<Mutex<VecDeque<Reply>>>,
    observed: ObservedRequests,
    started: mpsc::UnboundedSender<()>,
    cancelled: Arc<AtomicUsize>,
}
struct Http {
    base: String,
    state: HttpState,
    requests: mpsc::UnboundedReceiver<()>,
    task: JoinHandle<()>,
}
impl Drop for Http {
    fn drop(&mut self) {
        self.task.abort();
    }
}
struct RequestGuard {
    counter: Arc<AtomicUsize>,
    completed: bool,
}
impl Drop for RequestGuard {
    fn drop(&mut self) {
        if !self.completed {
            self.counter.fetch_add(1, Ordering::SeqCst);
        }
    }
}
async fn mock(State(state): State<HttpState>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    let original = headers
        .get("x-original-url")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    state
        .observed
        .lock()
        .unwrap()
        .push((original.into(), body.to_vec()));
    let reply = {
        let mut replies = state.replies.lock().unwrap();
        replies
            .iter()
            .position(|reply| original.contains(&reply.target))
            .and_then(|index| replies.remove(index))
    };
    let _ = state.started.send(());
    let mut guard = RequestGuard {
        counter: state.cancelled,
        completed: false,
    };
    let Some(reply) = reply else {
        guard.completed = true;
        return Response::builder()
            .status(StatusCode::NOT_IMPLEMENTED)
            .body(Body::from("没有匹配的离线响应"))
            .unwrap();
    };
    if let Some(barrier) = reply.barrier {
        barrier.wait().await;
    }
    sleep(reply.delay).await;
    let mut response = Response::builder().status(reply.status);
    for (name, value) in &reply.headers {
        response = response.header(name, value);
    }
    guard.completed = true;
    response.body(Body::from(reply.body)).unwrap()
}
impl Http {
    async fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (started, requests) = mpsc::unbounded_channel();
        let state = HttpState {
            replies: Arc::default(),
            observed: Arc::default(),
            started,
            cancelled: Arc::default(),
        };
        let app = Router::new().fallback(any(mock)).with_state(state.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            base,
            state,
            requests,
            task,
        }
    }
    fn push(&self, reply: Reply) {
        self.state.replies.lock().unwrap().push_back(reply);
    }
    fn count(&self) -> usize {
        self.state.observed.lock().unwrap().len()
    }
    fn drained(&self) {
        assert!(
            self.state.replies.lock().unwrap().is_empty(),
            "有离线响应未被实际 SDK 消费"
        );
    }
    async fn started(&mut self) {
        timeout(Duration::from_secs(3), self.requests.recv())
            .await
            .unwrap()
            .unwrap();
    }
    async fn cancelled(&self) {
        timeout(Duration::from_secs(3), async {
            while self.state.cancelled.load(Ordering::SeqCst) == 0 {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("JS 取消没有关闭 HTTP 请求");
    }
}

async fn environment(http: &Http) -> Environment {
    environment_with_options(http, RuntimeOptions::default()).await
}
async fn environment_with_options(http: &Http, options: RuntimeOptions) -> Environment {
    let client = OutboundClient::new(&NetworkConfig {
        allow_private: true,
        timeout_ms: 5000,
        ..NetworkConfig::default()
    })
    .unwrap();
    let environment = Environment::new(client, options, Callbacks::default())
        .await
        .unwrap();
    environment
        .load_scripts(
            vec![Script::new("sdk.bundle.js", SDK_BUNDLE)],
            CallOptions::default(),
            None,
        )
        .await
        .unwrap();
    // 完整保留原始 URL、请求头和请求体，所有 HTTPS/HTTP 地址都通过真实宿主桥改送本地。
    environment
        .evaluate(
            "offline-route.js",
            format!(
                r#"
        const originalFetch = __host.fetch;
        __host.fetch = (options, callback) => originalFetch({{
            ...options, url: {base:?} + '/mock',
            headers: {{ ...options.headers, 'x-original-url': options.url }},
        }}, callback);
    "#,
                base = http.base
            ),
            CallOptions::default(),
        )
        .await
        .unwrap();
    environment
}
fn operation(environment: &Environment, platform: &str) -> Operation {
    Operation {
        environment: environment.clone(),
        platform: platform.into(),
        options: CallOptions::with_timeout(Duration::from_secs(5)),
    }
}
fn search() -> SearchRequest {
    SearchRequest {
        query: "离线 & 测试".into(),
        page: 1,
        limit: 2,
    }
}
fn flat(platform: &str) -> Value {
    json!({"source":platform,"songmid":123,"hash":"abcdef0123","name":"测试曲目","singer":"歌手甲、歌手乙","singerId":42,
        "albumName":"测试专辑","albumId":77,"img":"https://image.example.test/a.jpg","interval":"03:21",
        "types":[{"type":"128k"},{"type":"hires"},{"type":"flac24bit"}],"opaque":{"nested":[1,null,"原样"]}})
}
fn artist_ref(platform: &str) -> ArtistRef {
    ArtistRef {
        platform: platform.into(),
        id: Some("42".into()),
        name: "测试歌手".into(),
        avatar: None,
        album_count: None,
    }
}
fn album_ref(platform: &str) -> AlbumRef {
    AlbumRef {
        platform: platform.into(),
        id: Some("77".into()),
        name: "".into(),
        artist: "".into(),
        artist_id: None,
        cover: None,
        publish_time: None,
        track_count: None,
    }
}

#[test]
fn 清单仅声明五平台原生能力() {
    let manifest: Manifest = serde_json::from_str(include_str!("../plugin.json")).unwrap();
    manifest.validate().unwrap();
    let platforms = &manifest.platform.unwrap().platforms;
    assert_eq!(platforms.len(), 5);
    let all = [
        "search.tracks",
        "search.artists",
        "search.albums",
        "track",
        "boards",
        "songlists",
        "artist",
        "artist.albums",
        "album",
        "lyric",
        "pic",
    ];
    for platform in platforms {
        let declared = platform
            .capabilities
            .iter()
            .map(|value| {
                serde_json::to_value(value)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect::<HashSet<_>>();
        for capability in all {
            assert_eq!(
                declared.contains(capability),
                supports(&platform.id, capability),
                "{} {capability}",
                platform.id
            );
        }
    }
    assert!(!supports("missing", "track"));
    assert!(!supports("kw", "artist"));
    assert!(!supports("mg", "artist.albums"));
    assert!(!supports("kg", "search.artists"));
}

macro_rules! normalization {
    ($($name:ident => $platform:literal),+ $(,)?) => { $(
        #[test] fn $name() {
            let raw = flat($platform);
            let track = model::track($platform, &raw).unwrap();
            track.validate_platform_result().unwrap();
            assert!(track.id.is_none());
            assert_eq!(track.extra, Some(raw));
            assert_eq!(track.key, if $platform == "kg" { "ABCDEF0123" } else { "123" });
            assert_eq!(track.duration_ms, 201000);
            assert_eq!(track.artists[0].id.as_deref(), Some("42"));
            assert!(track.artists[1].id.is_none());
            assert_eq!(track.qualities, [Quality::K128, Quality::Flac24bit]);
        }
    )+ };
}
normalization!(网易云原样归一化 => "wy", qq原样归一化 => "tx", 酷我原样归一化 => "kw", 酷狗原样归一化 => "kg", 咪咕原样归一化 => "mg");

#[test]
fn 时长符合go整数秒与六十进制规则() {
    for (raw, expected) in [
        (json!({"_interval":201.99,"interval":"00:01"}), 201000),
        (json!({"interval":"1:02:03"}), 3723000),
        (json!({"interval":123}), 123000),
        (json!({"interval":1.25}), 0),
        (json!({"interval":"-1:20"}), 0),
        (json!({"_interval":-1,"interval":"00:05"}), 5000),
        (json!({"interval":"18446744073709551615:01"}), 0),
        (json!({"_interval":1e100}), 0),
        (json!({"interval":null}), 0),
        (json!({"interval":{"bad":2}}), 0),
    ] {
        assert_eq!(model::duration(&raw), expected, "{raw}");
    }
}
#[test]
fn 音质别名去重与未知项过滤() {
    let value = json!({"types":[{"type":"hires"},{"type":"128k"},{"type":"master"},{"type":"flac24bit"},{"type":"未知"},{"type":"192k"}]});
    assert_eq!(
        model::qualities(&value),
        [
            Quality::K128,
            Quality::K192,
            Quality::Flac24bit,
            Quality::Master
        ]
    );
    assert_eq!(
        model::qualities(&json!({"types":[],"_types":{"320k":{},"flac":{}}})),
        [Quality::K320, Quality::Flac]
    );
    assert!(model::qualities(&json!({"types":[{"type":"未知"}]})).is_empty());
}
#[test]
fn 无效曲目键伪造平台空名称均过滤() {
    for key in ["", "0", "a/b", "含中文", "a.b", "a b", &"a".repeat(129)] {
        let mut raw = flat("wy");
        raw["songmid"] = json!(key);
        assert!(model::track("wy", &raw).is_none(), "{key}");
    }
    let mut raw = flat("tx");
    assert!(model::track("wy", &raw).is_none());
    raw["name"] = json!(" ");
    assert!(model::track("tx", &raw).is_none());
    raw["name"] = json!("曲名");
    raw["singer"] = Value::Null;
    assert_eq!(
        model::track("tx", &raw).unwrap().artists[0].name,
        "未知歌手"
    );
}
#[test]
fn 分页以原始总数判断不因无效曲目提前结束() {
    let mut invalid = flat("wy");
    invalid["songmid"] = json!("bad/key");
    let raw = json!({"list":[flat("wy"),invalid,flat("wy")],"total":"25","limit":3});
    let tracks = model::tracks("wy", &raw).unwrap();
    assert_eq!(tracks.len(), 1);
    assert!(model::page(tracks, &raw, 1, 3).unwrap().has_more);
    assert!(
        model::page::<Track>(vec![], &json!({"list":[null,null]}), 1, 2)
            .unwrap()
            .has_more
    );
    assert!(
        !model::page::<Track>(vec![], &json!({"list":[],"total":25}), 1, 0)
            .unwrap()
            .has_more
    );
    assert!(model::total(&json!({"total":-1})).is_err());
    assert!(model::list(&json!({"list":null})).is_err());
}
#[test]
fn 歌手专辑与歌单不同形状正确归一化() {
    let artist = model::artist(
        "wy",
        &json!({"id":42,"name":"歌手","albumSize":"7","picUrl":"https://img.example.test/42"}),
    )
    .unwrap();
    assert_eq!(artist.album_count, Some(7));
    let detail = model::artist_detail(
        "kg",
        &json!({"info":{"id":"42","name":"歌手","desc":"简介"},"count":{"album":7,"music":"10"}}),
        artist_ref("kg"),
    )
    .unwrap();
    assert_eq!(detail.track_count, Some(10));
    assert_eq!(detail.description.as_deref(), Some("简介"));
    assert!(model::artist_detail("kg", &json!({}), artist_ref("kg")).is_err());
    assert_eq!(
        model::artist("tx", &json!({"id":0,"mid":"MID42","name":"歌手"}))
            .unwrap()
            .id
            .as_deref(),
        Some("MID42")
    );
    let mut raw = flat("tx");
    raw["singerId"] = json!(0);
    raw["artistMid"] = json!("MID42");
    assert_eq!(
        model::track("tx", &raw).unwrap().artists[0].id.as_deref(),
        Some("MID42")
    );
    let album = model::album("tx", &json!({"id":5,"mid":"MID77","info":{"name":"专辑","author":"歌手","publishTime":"2020-01-02"},"count":"3"}),None).unwrap();
    assert_eq!(album.id.as_deref(), Some("MID77"));
    assert_eq!(album.publish_time, Some(1577923200000));
    assert_eq!(album.track_count, Some(3));
    let list = model::songlist_summary(
        &json!({"id":5,"name":"歌单","play_count":"1.2万","img":"file:///tmp/a"}),
    )
    .unwrap();
    assert_eq!(list.play_count, Some(12000));
    assert!(list.cover.is_none());
}
#[test]
fn 歌词封面与原样extra和最小回落() {
    let mut track = model::track("mg", &flat("mg")).unwrap();
    assert_eq!(
        model::music_info(&track).unwrap(),
        track.extra.clone().unwrap()
    );
    track.extra = None;
    let fallback = model::music_info(&track).unwrap();
    assert_eq!(fallback["copyrightId"], track.key);
    assert_eq!(fallback["_interval"], 201);
    track.extra = Some(json!([]));
    assert!(model::music_info(&track).is_err());
    assert!(model::lyrics(json!({"lyric":"","lxlyric":""})).is_err());
    let lyric = model::lyrics(
        json!({"lyric":"[00:01.00]正文","tlyric":"译文","rlyric":"罗马音","lxlyric":"逐字"}),
    )
    .unwrap();
    assert_eq!(lyric.tlyric.as_deref(), Some("译文"));
    assert_eq!(lyric.rlyric.as_deref(), Some("罗马音"));
    assert_eq!(lyric.lxlyric.as_deref(), Some("逐字"));
    assert_eq!(
        model::lyrics(json!({"lyric":"正文","tlyric":"\n译文\n"}))
            .unwrap()
            .tlyric
            .as_deref(),
        Some("\n译文\n")
    );
    for name in ["lyric", "tlyric", "rlyric", "lxlyric"] {
        let mut malformed = json!({"lyric":"正文"});
        malformed[name] = json!(7);
        assert_eq!(
            model::lyrics(malformed).unwrap_err().code,
            ErrorCode::Upstream
        );
    }
    assert!(model::pic(Value::Null).is_err());
    assert!(model::pic(json!("javascript:bad")).is_err());
    assert_eq!(
        model::pic(json!("https://image.example.test/a"))
            .unwrap()
            .url,
        "https://image.example.test/a"
    );
}
#[test]
fn 错误分类保留限流秒数但不泄漏堆栈() {
    for (code, expected) in [
        ("UNSUPPORTED", ErrorCode::Unsupported),
        ("NOT_FOUND", ErrorCode::NotFound),
        ("RATE_LIMITED", ErrorCode::RateLimited),
        ("ETIMEDOUT", ErrorCode::Timeout),
        ("BUSY", ErrorCode::Busy),
        ("ENOTFOUND", ErrorCode::Upstream),
        ("EHTTP", ErrorCode::Upstream),
    ] {
        let error = model::map_error(JsError::Exception(JsException {
            message: "失败".into(),
            code: Some(code.into()),
            retry_after: Some(2),
            stack: Some("不应该公开的堆栈".into()),
        }));
        assert_eq!(error.code, expected);
        assert_eq!(
            error.retry_after_ms,
            if expected == ErrorCode::RateLimited {
                Some(2000)
            } else {
                None
            }
        );
        assert!(!error.message.contains("堆栈"));
    }
    for code in ["ENOTFOUND", "EAI_AGAIN", "ECONNRESET", "ECONNREFUSED"] {
        let error = model::map_error(JsError::Exception(JsException {
            message: "upstream host not found".into(),
            code: Some(code.into()),
            retry_after: None,
            stack: None,
        }));
        assert_eq!(error.code, ErrorCode::Upstream);
    }
    assert_eq!(model::map_error(JsError::Busy).code, ErrorCode::Busy);
    assert_eq!(
        model::map_error(JsError::Cancelled).code,
        ErrorCode::Timeout
    );
    assert_eq!(model::map_error(JsError::Timeout).code, ErrorCode::Timeout);
}

#[tokio::test]
async fn 真实quickjs加载五平台入口和必要shims() {
    let http = Http::new().await;
    let env = environment(&http).await;
    env.evaluate("inspect.js", r#"
        globalThis.inspectSdk = () => ({
            platforms:Object.keys(__sdk).sort(), call:typeof __sdk_call, info:typeof __sdk_info,
            buffer:Buffer.from('中文').toString('base64'), url:new URL('/a?x=1','https://example.test').searchParams.get('x'),
            md5:require('crypto').createHash('md5').update('abc').digest('hex'),
            zipped:require('zlib').inflateSync(require('zlib').deflateSync(Buffer.from('解压测试'))).toString(),
            iconv:require('iconv-lite').decode(require('iconv-lite').encode('中文','gb18030'),'gb18030'),
            forbidden:(() => { try { require('fs'); return false } catch (_) { return true } })(),
        });
    "#,CallOptions::default()).await.unwrap();
    let value = env
        .call("inspectSdk", vec![], CallOptions::default())
        .await
        .unwrap();
    assert_eq!(value["platforms"], json!(["kg", "kw", "mg", "tx", "wy"]));
    assert_eq!(value["call"], "function");
    assert_eq!(value["info"], "function");
    assert_eq!(value["url"], "1");
    assert_eq!(value["md5"], "900150983cd24fb0d6963f7d28e17f72");
    assert_eq!(value["zipped"], "解压测试");
    assert_eq!(value["iconv"], "中文");
    assert_eq!(value["forbidden"], true);
    assert_eq!(http.count(), 0);
    let error = env
        .call(
            "__sdk_call",
            vec![json!("wy.__proto__.constructor"), json!([])],
            CallOptions::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(model::map_error(error).code, ErrorCode::Unsupported);
}
#[tokio::test]
async fn 五平台静态榜单无需网络且去掉宿主前缀() {
    let http = Http::new().await;
    let env = environment(&http).await;
    for platform in PLATFORMS {
        let boards = operation(&env, platform).boards(Empty {}).await.unwrap();
        assert!(!boards.items.is_empty(), "{platform}");
        assert!(
            boards
                .items
                .iter()
                .all(|board| !board.id.contains("__") && !board.name.is_empty())
        );
    }
    assert_eq!(http.count(), 0);
}

fn wy_song(key: u64) -> Value {
    json!({"id":key,"name":"测试曲目","ar":[{"id":42,"name":"测试歌手"}],"al":{"id":77,"name":"测试专辑","picUrl":"https://image.example.test/77"},
        "dt":201000,"l":{"size":1000},"h":{"size":2000},"sq":{"size":3000},"hr":{"size":4000},"privilege":{"id":key,"maxbr":999000}})
}
fn tx_song() -> Value {
    json!({"id":123,"mid":"123","name":"测试曲目","title":"测试曲目","interval":201,
        "singer":[{"id":42,"mid":"42","name":"测试歌手"}],"album":{"id":77,"mid":"77","name":"测试专辑"},
        "file":{"media_mid":"MEDIA123","size_128mp3":1000,"size_320mp3":2000,"size_flac":3000,"size_hires":4000}})
}
fn kw_search_song() -> Value {
    json!({"MUSICRID":"MUSIC_123","SONGNAME":"测试曲目","ARTIST":"测试歌手","ARTISTID":"42","ALBUM":"测试专辑","ALBUMID":"77","DURATION":"201",
        "N_MINFO":"level:1,bitrate:128,format:mp3,size:1mb;level:1,bitrate:320,format:mp3,size:2mb;level:1,bitrate:2000,format:flac,size:3mb;level:1,bitrate:4000,format:flac,size:4mb"})
}
fn kg_search_song() -> Value {
    json!({"Audioid":123,"FileHash":"abcdef0123","SongName":"测试曲目","Singers":[{"id":42,"name":"测试歌手"}],"AlbumName":"测试专辑","AlbumID":"77","Duration":201,"Grp":[],
        "FileSize":1000,"HQFileSize":2000,"HQFileHash":"HQ","SQFileSize":3000,"SQFileHash":"SQ","ResFileSize":4000,"ResFileHash":"HR","Image":"https://image.example.test/{size}"})
}
fn kg_info_song() -> Value {
    json!({"songname":"测试曲目","author_name":"测试歌手","authors":[{"author_id":42}],"album_info":{"album_name":"测试专辑","album_id":"77"},"img":"https://image.example.test/{size}",
        "audio_info":{"audio_id":123,"hash":"abcdef0123","timelength":"201000","filesize":"1000","filesize_320":"2000","hash_320":"HQ","filesize_flac":"3000","hash_flac":"SQ","filesize_high":"4000","hash_high":"HR"}})
}
fn mg_search_song() -> Value {
    json!({"songId":"123","copyrightId":"COPYRIGHT123","name":"测试曲目","singerList":[{"id":"42","name":"测试歌手"}],"album":"测试专辑","albumId":"77","duration":201,
        "img3":"https://image.example.test/77","audioFormats":[{"formatType":"PQ","asize":1000},{"formatType":"HQ","asize":2000},{"formatType":"SQ","asize":3000},{"formatType":"ZQ24","asize":4000}]})
}
fn mg_info_song(key: &str) -> Value {
    json!({"songId":key,"copyrightId":format!("COPYRIGHT{key}"),"songName":"测试曲目","artists":[{"id":"42","name":"测试歌手"}],"album":"测试专辑","albumId":"77","length":"00:03:21",
        "albumImgs":[{"img":"https://image.example.test/77"}],"newRateFormats":[{"formatType":"PQ","size":1000},{"formatType":"HQ","size":2000},{"formatType":"SQ","size":3000},{"formatType":"ZQ","size":4000}]})
}
fn search_reply(platform: &str) -> Reply {
    match platform {
        "wy" => Reply::json(
            "/eapi/batch",
            json!({"code":200,"result":{"songs":[wy_song(123)],"songCount":7}}),
        ),
        "tx" => Reply::json(
            "musicu.fcg",
            json!({"code":0,"req":{"code":0,"data":{"body":{"item_song":[tx_song()]},"meta":{"estimate_sum":7}}}}),
        ),
        "kw" => Reply::json(
            "search.kuwo.cn",
            json!({"TOTAL":"7","SHOW":"1","abslist":[kw_search_song()]}),
        ),
        "kg" => Reply::json(
            "song_search_v2",
            json!({"error_code":0,"data":{"total":7,"lists":[kg_search_song()]}}),
        ),
        "mg" => Reply::json(
            "searchAll",
            json!({"code":"000000","songResultData":{"resultList":[[mg_search_song()]],"totalCount":"7"}}),
        ),
        _ => unreachable!(),
    }
}
fn track_reply(platform: &str) -> Reply {
    match platform {
        "wy" => Reply::json(
            "/song/detail",
            json!({"code":200,"songs":[wy_song(123)],"privileges":[{"id":123,"maxbr":999000}]}),
        ),
        "tx" => Reply::json(
            "musicu.fcg",
            json!({"code":0,"req":{"code":0,"data":{"track_info":tx_song()}}}),
        ),
        "kw" => Reply::json(
            "musicInfo?mid=123",
            json!({"code":200,"data":{"name":"测试曲目","artist":"测试歌手","album":"测试专辑","albumid":77,"pic":"https://image.example.test/77","songTimeMinutes":"03:21","hasLossless":true}}),
        ),
        "kg" => Reply::json(
            "album_audio/audio",
            json!({"error_code":0,"data":[[kg_info_song()]]}),
        ),
        "mg" => Reply::json(
            "resourceinfo.do",
            json!({"code":"000000","resource":[mg_info_song("123")]}),
        ),
        _ => unreachable!(),
    }
}
macro_rules! real_search {
    ($($name:ident => $platform:literal),+ $(,)?) => { $(
        #[tokio::test] async fn $name() {
            let http = Http::new().await; http.push(search_reply($platform));
            let env = environment(&http).await;
            let page = operation(&env,$platform).search_tracks(search()).await.unwrap();
            assert_eq!(page.total,Some(7)); assert!(page.has_more); assert_eq!(page.items.len(),1);
            let track = &page.items[0]; track.validate_platform_result().unwrap();
            assert_eq!(track.name,"测试曲目"); assert_eq!(track.duration_ms,201000);
            assert_eq!(track.artists[0].id.as_deref(),Some("42"));
            assert_eq!(track.qualities,[Quality::K128,Quality::K320,Quality::Flac,Quality::Flac24bit]);
            assert_eq!(track.extra.as_ref().unwrap()["source"],$platform);
            if $platform == "mg" { assert_eq!(track.key,"123"); assert_eq!(track.extra.as_ref().unwrap()["copyrightId"],"COPYRIGHT123"); }
            assert_eq!(http.count(),1); http.drained();
        }
    )+ };
}
real_search!(网易云真实搜索 => "wy", qq真实搜索 => "tx", 酷我真实搜索 => "kw", 酷狗真实搜索 => "kg", 咪咕真实搜索 => "mg");

#[tokio::test]
async fn 满页缺少总数时过滤或去重后仍可翻页() {
    let http = Http::new().await;
    let env = environment(&http).await;
    for (platform, path, body) in [
        (
            "kg",
            "song_search_v2",
            json!({
                "error_code":0, "data":{"lists":[kg_search_song(), kg_search_song()]}
            }),
        ),
        (
            "tx",
            "musicu.fcg",
            json!({
                "code":0, "req":{"code":0, "data":{"body":{"item_song":[tx_song(), {}]}}}
            }),
        ),
        (
            "mg",
            "searchAll",
            json!({
                "code":"000000", "songResultData":{"resultList":[[mg_search_song()], [mg_search_song()]]}
            }),
        ),
    ] {
        for (limit, has_more) in [(2, true), (3, false)] {
            http.push(Reply::json(path, body.clone()));
            let page = operation(&env, platform)
                .search_tracks(SearchRequest {
                    query: "测试曲目".into(),
                    page: 1,
                    limit,
                })
                .await
                .unwrap();
            assert_eq!(page.items.len(), 1, "{platform}");
            assert_eq!(page.total, None, "{platform}");
            assert_eq!(page.has_more, has_more, "{platform} limit={limit}");
        }
    }
    http.drained();
}

#[tokio::test]
async fn 网易云单曲搜索保留有效曲目和缺少总数时的原始分页() {
    let http = Http::new().await;
    let env = environment(&http).await;
    http.push(Reply::json(
        "/eapi/batch",
        json!({"code":200,"result":{"songs":[
            wy_song(123), null,
            {"id":124,"name":"第二首","ar":[null,{"id":43,"name":"歌手乙"}],"al":null},
            {"id":125,"name":"第三首"}
        ]}}),
    ));
    let page = operation(&env, "wy")
        .search_tracks(SearchRequest {
            query: "落花雨".into(),
            page: 2,
            limit: 4,
        })
        .await
        .unwrap();
    assert_eq!(page.total, None);
    assert!(page.has_more);
    let keys: Vec<_> = page.items.iter().map(|track| track.key.as_str()).collect();
    assert_eq!(keys, ["123", "124", "125"]);
    assert_eq!(
        page.items[0].album.as_ref().unwrap().id.as_deref(),
        Some("77")
    );
    assert_eq!(page.items[1].artists[0].id.as_deref(), Some("43"));
    assert!(page.items[1].album.is_none());
    assert_eq!(page.items[2].artists[0].name, "未知歌手");
    assert_eq!(http.count(), 1);
    http.drained();
}

#[tokio::test]
async fn 网易云单曲搜索区分零命中和无效响应并且只请求一次() {
    let http = Http::new().await;
    let env = environment(&http).await;
    for result in [json!({"songCount":0}), json!({"songCount":0,"songs":[]})] {
        http.push(Reply::json(
            "/eapi/batch",
            json!({"code":200,"result":result}),
        ));
        let page = operation(&env, "wy").search_tracks(search()).await.unwrap();
        assert!(page.items.is_empty());
        assert_eq!(page.total, Some(0));
        assert!(!page.has_more);
    }
    let failures = [
        json!({"code":400,"data":null}),
        json!({"code":200,"result":{"songCount":1}}),
        json!({"code":200,"result":{"songs":{}}}),
        json!({"code":200,"result":{"songs":[null,{}]}}),
        json!({"code":200,"result":{"songs":[{"id":"0","name":"无效键"},{"id":"bad/key","name":"无效键"}]}}),
    ];
    for body in &failures {
        http.push(Reply::json("/eapi/batch", body.clone()));
        let error = operation(&env, "wy")
            .search_tracks(search())
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Upstream);
    }
    assert_eq!(http.count(), 2 + failures.len());
    http.drained();
}

macro_rules! real_track {
    ($($name:ident => $platform:literal),+ $(,)?) => { $(
        #[tokio::test] async fn $name() {
            let http = Http::new().await; http.push(track_reply($platform));
            let env = environment(&http).await;
            let key = if $platform == "kg" { "abcdef0123" } else { "123" };
            let track = operation(&env,$platform).track(TrackRequest{key:key.into()}).await.unwrap();
            track.validate_platform_result().unwrap(); assert_eq!(track.duration_ms,201000); assert_eq!(track.name,"测试曲目");
            assert_eq!(http.count(),1); http.drained();
        }
    )+ };
}
real_track!(网易云真实单曲 => "wy", qq真实单曲 => "tx", 酷我真实单曲 => "kw", 酷狗真实单曲 => "kg", 咪咕真实单曲 => "mg");

#[tokio::test]
async fn 酷狗缺少有效无损文件大小时搜索和详情只声明可用音质() {
    let http = Http::new().await;
    let env = environment(&http).await;
    let mut song = kg_search_song();
    song["HQFileSize"] = json!("2000");
    song["SQFileSize"] = json!("0");
    song.as_object_mut().unwrap().remove("ResFileSize");
    http.push(Reply::json(
        "song_search_v2",
        json!({"error_code":0,"data":{"total":1,"lists":[song]}}),
    ));
    let mut info = kg_info_song();
    info["audio_info"]["filesize_320"] = json!(2000);
    info["audio_info"]["filesize_flac"] = Value::Null;
    info["audio_info"]["filesize_high"] = json!(0);
    http.push(Reply::json(
        "album_audio/audio",
        json!({"error_code":0,"data":[[info]]}),
    ));

    let page = operation(&env, "kg").search_tracks(search()).await.unwrap();
    let detail = operation(&env, "kg")
        .track(TrackRequest {
            key: page.items[0].key.clone(),
        })
        .await
        .unwrap();
    for track in [&page.items[0], &detail] {
        assert_eq!(track.qualities, [Quality::K128, Quality::K320]);
        let extra = track.extra.as_ref().unwrap();
        let types = extra["types"].as_array().unwrap();
        let by_type = extra["_types"].as_object().unwrap();
        assert_eq!(types.len(), 2);
        assert_eq!(by_type.len(), 2);
        for (entry, (kind, hash)) in types.iter().zip([("128k", "abcdef0123"), ("320k", "HQ")]) {
            assert_eq!(entry["type"], kind);
            assert_eq!(entry["hash"], hash);
            assert_eq!(by_type[kind]["hash"], hash);
            assert_eq!(by_type[kind]["size"], entry["size"]);
        }
    }
    http.drained();
}
