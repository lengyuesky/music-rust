//! 曲库领域隔离测试：平台边界可控，数据库和事务使用真实 SQLite，不访问公网。

use std::{
    collections::HashMap,
    sync::{
        Mutex,
        atomic::{AtomicI64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures_util::future::BoxFuture;
use lxsc_proto::{
    AlbumRef, ArtistRef, Page, PlatformCapability, PlatformSpec, TrackAlbum, TrackArtist,
    host::{
        CatalogSearchRequest, CatalogSearchTracksRequest, CatalogSonglistTagsRequest, CoverTarget,
    },
    platform::{ArtistResponse, BoardTracksResponse, SonglistResponse},
};
use serde_json::{Value, json};
use tokio::{
    sync::{Notify, Semaphore},
    time::timeout,
};

use super::*;
use backend::{Operation, Platforms};
use cache::{Fetched, Policy};

struct TestClock {
    time: Arc<AtomicI64>,
    changed: Arc<Notify>,
    timers: AtomicUsize,
}
impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.time.load(Ordering::Acquire)
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
        let deadline = self.now_ms() + i64::try_from(duration.as_millis()).unwrap();
        let time = self.time.clone();
        let changed = self.changed.clone();
        self.timers.fetch_add(1, Ordering::AcqRel);
        Box::pin(async move {
            loop {
                let notification = changed.notified();
                tokio::pin!(notification);
                notification.as_mut().enable();
                if time.load(Ordering::Acquire) >= deadline {
                    return;
                }
                notification.await;
            }
        })
    }
}
impl TestClock {
    fn advance(&self, milliseconds: i64) {
        self.time.fetch_add(milliseconds, Ordering::AcqRel);
        self.changed.notify_waiters();
    }
}

type Handler =
    dyn Fn(String, Operation, Value) -> BoxFuture<'static, CatalogResult<Value>> + Send + Sync;
struct MockPlatforms {
    ready: Vec<PlatformSpec>,
    handler: Arc<Handler>,
    calls: Mutex<Vec<(String, Operation, Value)>>,
}
#[async_trait]
impl Platforms for MockPlatforms {
    fn ready(&self) -> Vec<PlatformSpec> {
        self.ready.clone()
    }
    async fn call(
        &self,
        platform: &str,
        operation: Operation,
        input: Value,
    ) -> CatalogResult<Value> {
        self.calls
            .lock()
            .unwrap()
            .push((platform.into(), operation, input.clone()));
        (self.handler)(platform.into(), operation, input).await
    }
}
impl MockPlatforms {
    fn count(&self, operation: Operation) -> usize {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, op, _)| *op == operation)
            .count()
    }
}

#[derive(Default)]
struct TestSettings(Mutex<CatalogSettingsValues>);

#[async_trait]
impl CatalogSettings for TestSettings {
    async fn snapshot(&self) -> CatalogResult<CatalogSettingsValues> {
        Ok(self.0.lock().unwrap().clone())
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    catalog: Catalog,
    db: Db,
    settings: Arc<TestSettings>,
    clock: Arc<TestClock>,
    platforms: Arc<MockPlatforms>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.catalog.stop();
    }
}

fn all_capabilities() -> Vec<PlatformCapability> {
    vec![
        PlatformCapability::SearchTracks,
        PlatformCapability::SearchArtists,
        PlatformCapability::SearchAlbums,
        PlatformCapability::Track,
        PlatformCapability::Boards,
        PlatformCapability::Songlists,
        PlatformCapability::Artist,
        PlatformCapability::ArtistAlbums,
        PlatformCapability::Album,
        PlatformCapability::Lyric,
        PlatformCapability::Pic,
    ]
}
fn track(platform: &str, key: &str) -> Track {
    Track {
        id: None,
        platform: platform.into(),
        key: key.into(),
        name: format!("歌曲{key}"),
        artists: vec![TrackArtist {
            name: "歌手".into(),
            id: Some("artist-1".into()),
        }],
        album: Some(TrackAlbum {
            name: "专辑".into(),
            id: Some(format!("album-{key}")),
        }),
        duration_ms: 100_000,
        cover: None,
        qualities: Vec::new(),
        extra: Some(json!({"source":platform,"songmid":key,"nested":{"keep":[1,2]}})),
    }
}
fn hosted(mut track: Track) -> Track {
    track.id = Some(track.host_id());
    track
}
fn page(tracks: Vec<Track>, more: bool) -> Value {
    json!({"items":tracks,"total":null,"hasMore":more})
}
fn lyrics(text: &str) -> Lyrics {
    Lyrics {
        lyric: format!("[00:01.00]{text}"),
        tlyric: None,
        rlyric: None,
        lxlyric: None,
    }
}
fn artist(platform: &str) -> ArtistRef {
    ArtistRef {
        platform: platform.into(),
        id: None,
        name: "歌手".into(),
        avatar: None,
        album_count: None,
    }
}
fn album(platform: &str) -> AlbumRef {
    AlbumRef {
        platform: platform.into(),
        id: None,
        name: "专辑".into(),
        artist: "歌手".into(),
        artist_id: None,
        cover: None,
        publish_time: None,
        track_count: None,
    }
}
fn search(platforms: &[&str], query: &str) -> CatalogSearchRequest {
    CatalogSearchRequest {
        query: query.into(),
        platforms: Some(
            platforms
                .iter()
                .map(|platform| (*platform).into())
                .collect(),
        ),
        page: 1,
        limit: 20,
    }
}

async fn fixture(
    capabilities: Vec<PlatformCapability>,
    handler: impl Fn(String, Operation, Value) -> BoxFuture<'static, CatalogResult<Value>>
    + Send
    + Sync
    + 'static,
) -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let db = Db::open(directory.path()).await.unwrap();
    let clock = Arc::new(TestClock {
        time: Arc::new(AtomicI64::new(1_700_000_000_000)),
        changed: Arc::new(Notify::new()),
        timers: AtomicUsize::new(0),
    });
    let platforms = Arc::new(MockPlatforms {
        ready: ["fa", "fb", "fc"]
            .map(|id| PlatformSpec {
                id: id.into(),
                name: id.into(),
                capabilities: capabilities.clone(),
            })
            .to_vec(),
        handler: Arc::new(handler),
        calls: Mutex::new(Vec::new()),
    });
    let settings = Arc::new(TestSettings::default());
    let catalog = Catalog::assemble(
        db.clone(),
        platforms.clone(),
        settings.clone(),
        clock.clone(),
        Arc::new(NoMetadataHttp),
        Arc::new(NoSourceMetadata),
        0,
    );
    Fixture {
        _dir: directory,
        catalog,
        db,
        settings,
        clock,
        platforms,
    }
}

/// 资料库分页回归复用真实 Catalog 的协议校验、缓存与临时元数据落库。
pub(crate) fn songlist_catalog(db: Db, replies: Vec<SonglistResponse>) -> Catalog {
    let platforms = Arc::new(MockPlatforms {
        ready: vec![PlatformSpec {
            id: "fx".into(),
            name: "测试平台".into(),
            capabilities: vec![PlatformCapability::Songlists],
        }],
        handler: Arc::new(move |platform, operation, input| {
            assert_eq!(platform, "fx");
            assert_eq!(operation, Operation::Songlist);
            assert_eq!(input["id"], "list-1");
            let page = input["page"].as_u64().expect("歌单请求须包含页码");
            let index = usize::try_from(page - 1).expect("测试页码可转为数组索引");
            let reply = replies.get(index).cloned();
            Box::pin(async move {
                reply
                    .map(|reply| json!(reply))
                    .ok_or_else(|| CatalogError::upstream("测试歌单没有对应分页"))
            })
        }),
        calls: Mutex::new(Vec::new()),
    });
    Catalog::assemble(
        db,
        platforms,
        Arc::new(TestSettings::default()),
        Arc::new(SystemClock),
        Arc::new(NoMetadataHttp),
        Arc::new(NoSourceMetadata),
        0,
    )
}

/// 播放换源回归：平台 tx 的搜索固定返回给定曲目。
pub(crate) fn cross_catalog(db: Db, tracks: Vec<Track>) -> Catalog {
    let platforms = Arc::new(MockPlatforms {
        ready: vec![PlatformSpec {
            id: "tx".into(),
            name: "测试换源平台".into(),
            capabilities: vec![PlatformCapability::SearchTracks],
        }],
        handler: Arc::new(move |platform, operation, _| {
            assert_eq!(
                (platform.as_str(), operation),
                ("tx", Operation::SearchTracks)
            );
            let reply = page(tracks.clone(), false);
            Box::pin(async move { Ok(reply) })
        }),
        calls: Mutex::new(Vec::new()),
    });
    Catalog::assemble(
        db,
        platforms,
        Arc::new(TestSettings::default()),
        Arc::new(SystemClock),
        Arc::new(NoMetadataHttp),
        Arc::new(NoSourceMetadata),
        0,
    )
}

#[test]
fn 平台未找到保持调试日志而其他调用失败可见且不改变前端提示() {
    #[derive(Clone)]
    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let output = Arc::new(Mutex::new(Vec::new()));
    let capture = Capture(output.clone());
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(move || capture.clone())
        .finish();
    let dispatch = crate::sources::tests::capture_dispatch(subscriber);
    tracing::dispatcher::with_default(&dispatch, || {
        for (code, status) in [
            (ErrorCode::NotFound, reqwest::StatusCode::NOT_FOUND),
            (ErrorCode::Upstream, reqwest::StatusCode::BAD_GATEWAY),
            (
                ErrorCode::RateLimited,
                reqwest::StatusCode::TOO_MANY_REQUESTS,
            ),
        ] {
            let mut error = PluginError::new(code.clone(), "上游测试消息");
            error.retry_after_ms = Some(2000);
            let public = CatalogError::platform(CallError::Remote { status, error }).protocol();
            assert_eq!(public.code, code);
            assert_eq!(public.message, "平台未能返回请求的元数据");
            assert_eq!(public.retry_after_ms, Some(2000));
        }
        for (call, code, message) in [
            (
                CallError::Timeout,
                ErrorCode::Timeout,
                "曲库上游调用超过截止时间",
            ),
            (
                CallError::InvalidResponse("测试无效响应"),
                ErrorCode::Upstream,
                "平台响应不符合协议",
            ),
            (
                CallError::InvalidHandle,
                ErrorCode::Upstream,
                "平台响应不符合协议",
            ),
            (
                CallError::Unsupported,
                ErrorCode::Unsupported,
                "平台没有声明此能力",
            ),
        ] {
            let public = CatalogError::platform(call).protocol();
            assert_eq!(public.code, code);
            assert_eq!(public.message, message);
        }
        // 仅构造请求错误，不发起网络访问。
        let error = reqwest::Client::new().get("无效网址").build().unwrap_err();
        let public = CatalogError::platform(CallError::Transport(error)).protocol();
        assert_eq!(public.code, ErrorCode::Upstream);
        assert_eq!(public.message, "无法与平台插件通信");
    });
    let logs = String::from_utf8(output.lock().unwrap().clone()).unwrap();
    let levels = logs
        .lines()
        .filter(|line| line.contains("平台插件调用失败"))
        .map(|line| line.split_whitespace().next().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        levels,
        [
            "DEBUG", "WARN", "WARN", "WARN", "WARN", "WARN", "WARN", "WARN"
        ]
    );
}

fn ordinary_handler(
    platform: String,
    operation: Operation,
    input: Value,
) -> BoxFuture<'static, CatalogResult<Value>> {
    Box::pin(async move {
        match operation {
            Operation::Track => Ok(json!(track(&platform, input["key"].as_str().unwrap()))),
            Operation::SearchTracks => Ok(page(
                vec![track(&platform, "1"), track(&platform, "2")],
                false,
            )),
            Operation::Lyric => Ok(json!(lyrics("平台歌词"))),
            Operation::Pic => Ok(json!({"url":"https://cdn.example/platform.jpg"})),
            _ => Err(CatalogError::unsupported()),
        }
    })
}

async fn until(mut condition: impl FnMut() -> bool) {
    timeout(Duration::from_secs(3), async {
        while !condition() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn 曲目缓存落库保序与extra透传() {
    let fixture = fixture(all_capabilities(), ordinary_handler).await;
    let result = fixture
        .catalog
        .search_tracks(search(&["fa"], "歌曲"))
        .await
        .unwrap();
    assert_eq!(result.items[0].id.as_deref(), Some("tr-fa-1"));
    assert_eq!(result.items[0].extra, track("fa", "1").extra);
    let ids = vec![
        "tr-fa-2".into(),
        "tr-fa-missing".into(),
        "tr-fa-1".into(),
        "tr-fa-2".into(),
    ];
    let local = fixture.catalog.tracks(&ids).await.unwrap();
    assert_eq!(
        local
            .iter()
            .map(|track| track.key.as_str())
            .collect::<Vec<_>>(),
        vec!["2", "1", "2"]
    );
    assert_eq!(fixture.platforms.count(Operation::Track), 0);
    assert!(
        fixture
            .db
            .search_tracks("", 100, 0)
            .await
            .unwrap()
            .items
            .is_empty()
    );
    fixture
        .catalog
        .ensure_tracks(&["tr-fa-1".into()])
        .await
        .unwrap();
    let permanent = fixture.db.search_tracks("歌曲1", 100, 0).await.unwrap();
    assert_eq!(permanent.items.len(), 1);
    assert_eq!(permanent.items[0].extra, result.items[0].extra);
    assert!(
        serde_json::to_value(permanent.items[0].clone().without_extra())
            .unwrap()
            .get("extra")
            .is_none()
    );
}

#[tokio::test]
async fn 一小时窗口到期而永久曲目始终可用() {
    let fixture = fixture(all_capabilities(), ordinary_handler).await;
    let now = fixture.clock.now_ms();
    fixture
        .catalog
        .remember(&[hosted(track("fa", "one"))])
        .await
        .unwrap();
    assert_eq!(
        fixture
            .db
            .catalog_tracks_at(vec!["tr-fa-one".into()], now + 3_599_999)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        fixture
            .db
            .catalog_tracks_at(vec!["tr-fa-one".into()], now + 3_600_000)
            .await
            .unwrap()
            .is_empty()
    );
    fixture.clock.advance(3_600_000);
    assert_eq!(
        fixture
            .catalog
            .track("tr-fa-one", true)
            .await
            .err()
            .unwrap()
            .protocol()
            .code,
        ErrorCode::NotFound
    );
    assert_eq!(fixture.platforms.count(Operation::Track), 0);
    fixture.catalog.track("tr-fa-one", false).await.unwrap();
    fixture
        .catalog
        .ensure_tracks(&["tr-fa-one".into()])
        .await
        .unwrap();
    fixture.clock.advance(10 * 24 * 3_600_000);
    assert!(
        fixture
            .catalog
            .track("tr-fa-one", true)
            .await
            .unwrap()
            .extra
            .is_some()
    );
    let reopened = Db::open(fixture._dir.path()).await.unwrap();
    assert_eq!(
        reopened
            .catalog_tracks_at(vec!["tr-fa-one".into()], fixture.clock.now_ms())
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn 再次返回曲目续发窗口且容量不会提前淘汰() {
    let fixture = fixture(all_capabilities(), ordinary_handler).await;
    let tracks = (0..5001)
        .map(|index| hosted(track("fa", &index.to_string())))
        .collect::<Vec<_>>();
    fixture.catalog.remember(&tracks).await.unwrap();
    fixture.clock.advance(59 * 60_000);
    fixture.catalog.track("tr-fa-0", true).await.unwrap();
    fixture.clock.advance(2 * 60_000);
    assert!(fixture.catalog.track("tr-fa-0", true).await.is_ok());
    assert!(fixture.catalog.track("tr-fa-5000", true).await.is_err());
}

#[tokio::test]
async fn 写事务预检缺失列表与外层回滚() {
    let fixture = fixture(all_capabilities(), ordinary_handler).await;
    fixture.catalog.track("tr-fa-1", false).await.unwrap();
    let error = fixture
        .catalog
        .prepare_tracks(&[
            "tr-fa-1".into(),
            "tr-fa-x".into(),
            "tr-fa-y".into(),
            "tr-fa-x".into(),
        ])
        .await
        .err()
        .unwrap();
    assert_eq!(error.missing_ids().unwrap(), ["tr-fa-x", "tr-fa-y"]);
    let prepared = fixture
        .catalog
        .prepare_tracks(&["tr-fa-1".into()])
        .await
        .unwrap();
    fixture.clock.advance(2 * 3_600_000);
    let rollback = prepared.clone();
    let result: anyhow::Result<()> = fixture
        .db
        .main_write_tx(move |tx| {
            rollback.persist_in(tx)?;
            tx.execute("INSERT INTO settings VALUES ('rollback','1')", [])?;
            anyhow::bail!("主动回滚")
        })
        .await;
    assert!(result.is_err());
    assert_eq!(
        fixture.db.search_tracks("", 20, 0).await.unwrap().total,
        Some(0)
    );
    assert!(fixture.db.setting("rollback").await.unwrap().is_none());
    fixture
        .db
        .main_write_tx(move |tx| prepared.persist_in(tx))
        .await
        .unwrap();
    assert!(fixture.catalog.track("tr-fa-1", true).await.is_ok());
}

#[tokio::test]
async fn 本地全文索引短词通配符引号更新与稳定分页() {
    let fixture = fixture(all_capabilities(), ordinary_handler).await;
    let mut first = hosted(track("fa", "1"));
    first.name = "一首歌曲名字".into();
    first.artists[0].name = "张三歌手".into();
    first.album.as_mut().unwrap().name = "专辑名字".into();
    let mut second = hosted(track("fa", "2"));
    second.name = "带有\"引号的歌名".into();
    fixture
        .db
        .upsert_tracks(vec![first.clone(), second])
        .await
        .unwrap();
    for query in ["歌曲名", "歌曲", "张三歌", "专辑名"] {
        assert_eq!(
            fixture
                .catalog
                .local_search(query, 20, 0)
                .await
                .unwrap()
                .items
                .len(),
            1,
            "{query}"
        );
    }
    assert_eq!(
        fixture
            .db
            .search_tracks("%", 20, 0)
            .await
            .unwrap()
            .items
            .len(),
        2
    );
    assert_eq!(
        fixture
            .db
            .search_tracks("\"引号", 20, 0)
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    assert!(
        fixture
            .db
            .search_tracks("\" OR name:*", 20, 0)
            .await
            .unwrap()
            .items
            .is_empty()
    );
    let first_page = fixture.db.search_tracks("", 1, 0).await.unwrap();
    let second_page = fixture.db.search_tracks("", 1, 1).await.unwrap();
    assert!(first_page.has_more);
    assert!(!second_page.has_more);
    assert_ne!(first_page.items[0].id, second_page.items[0].id);
    first.name = "另一个名字".into();
    fixture.db.upsert_tracks(vec![first]).await.unwrap();
    assert!(
        fixture
            .db
            .search_tracks("歌曲名", 20, 0)
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert_eq!(
        fixture
            .db
            .search_tracks("个名字", 20, 0)
            .await
            .unwrap()
            .items
            .len(),
        1
    );
}

#[tokio::test]
async fn 失败缓存三十秒命中不续期且超时不缓存() {
    let fixture = fixture(all_capabilities(), |_platform, _operation, input| {
        Box::pin(async move {
            Err(if input["key"] == "timeout" {
                CatalogError::timeout()
            } else {
                CatalogError::not_found("不存在")
            })
        })
    })
    .await;
    assert!(fixture.catalog.track("tr-fa-missing", false).await.is_err());
    fixture.clock.advance(29_999);
    assert!(fixture.catalog.track("tr-fa-missing", false).await.is_err());
    assert_eq!(fixture.platforms.count(Operation::Track), 1);
    fixture.clock.advance(1);
    assert!(fixture.catalog.track("tr-fa-missing", false).await.is_err());
    assert_eq!(fixture.platforms.count(Operation::Track), 2);
    for _ in 0..2 {
        assert!(fixture.catalog.track("tr-fa-timeout", false).await.is_err());
    }
    assert_eq!(fixture.platforms.count(Operation::Track), 4);
}

#[tokio::test]
async fn 在途请求合并且单个等待者取消不影响其它请求() {
    let started = Arc::new(Notify::new());
    let release = Arc::new(Semaphore::new(0));
    let fixture = fixture(all_capabilities(), {
        let (started, release) = (started.clone(), release.clone());
        move |platform, _, _| {
            let (started, release) = (started.clone(), release.clone());
            Box::pin(async move {
                started.notify_one();
                let _released = release.acquire().await.unwrap();
                Ok(json!(track(&platform, "one")))
            })
        }
    })
    .await;
    let first = {
        let catalog = fixture.catalog.clone();
        tokio::spawn(async move { catalog.track("tr-fa-one", false).await })
    };
    started.notified().await;
    let second = {
        let catalog = fixture.catalog.clone();
        tokio::spawn(async move { catalog.track("tr-fa-one", false).await })
    };
    let key = "platform/fa/track/1800:{\"key\":\"one\"}";
    until(|| fixture.catalog.0.cache.waiters(key) == 2).await;
    first.abort();
    let _ = first.await;
    until(|| fixture.catalog.0.cache.waiters(key) == 1).await;
    release.add_permits(1);
    assert!(second.await.unwrap().is_ok());
    assert_eq!(fixture.platforms.count(Operation::Track), 1);
}

struct DropSignal(Arc<AtomicUsize>);
impl Drop for DropSignal {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::AcqRel);
    }
}

#[tokio::test]
async fn 最后等待者取消会断开旧工作且新请求不被污染() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let number = Arc::new(AtomicUsize::new(0));
    let fixture = fixture(all_capabilities(), {
        let (dropped, number) = (dropped.clone(), number.clone());
        move |platform, _, _| {
            let (dropped, number) = (dropped.clone(), number.clone());
            Box::pin(async move {
                let _signal = DropSignal(dropped);
                if number.fetch_add(1, Ordering::AcqRel) == 0 {
                    std::future::pending::<()>().await;
                }
                Ok(json!(track(&platform, "one")))
            })
        }
    })
    .await;
    let first = {
        let catalog = fixture.catalog.clone();
        tokio::spawn(async move { catalog.track("tr-fa-one", false).await })
    };
    until(|| number.load(Ordering::Acquire) == 1).await;
    first.abort();
    let _ = first.await;
    until(|| dropped.load(Ordering::Acquire) == 1).await;
    assert!(fixture.catalog.track("tr-fa-one", false).await.is_ok());
    assert_eq!(fixture.platforms.count(Operation::Track), 2);
}

#[tokio::test]
async fn 整榜生命周期工作不因页面取消而中断() {
    let fixture = fixture(all_capabilities(), ordinary_handler).await;
    let cache = fixture.catalog.0.cache.clone();
    let release = Arc::new(Semaphore::new(0));
    let first = {
        let cache = cache.clone();
        let release = release.clone();
        tokio::spawn(async move {
            cache
                .load(
                    "persistent-flight".into(),
                    Policy {
                        ttl: Duration::from_secs(30),
                        failures: false,
                        keep_alive: true,
                        deadline: Duration::from_secs(5),
                    },
                    move || async move {
                        let _released = release.acquire().await.unwrap();
                        Ok(Fetched::cached(json!(1)))
                    },
                )
                .await
        })
    };
    until(|| cache.waiters("persistent-flight") == 1).await;
    first.abort();
    let _ = first.await;
    release.add_permits(1);
    until(|| cache.peek("persistent-flight").is_some()).await;
    assert_eq!(cache.peek("persistent-flight").unwrap().unwrap(), json!(1));
}

#[tokio::test]
async fn 多平台交错合并部分失败与全部失败() {
    let fixture = fixture(all_capabilities(), |platform, _, _| {
        Box::pin(async move {
            if platform == "fc" {
                Err(CatalogError::upstream("失败"))
            } else {
                Ok(page(
                    (1..=if platform == "fa" { 3 } else { 1 })
                        .map(|key| track(&platform, &key.to_string()))
                        .collect(),
                    platform == "fb",
                ))
            }
        })
    })
    .await;
    let result = fixture
        .catalog
        .search_tracks(search(&["fa", "fb", "fc", "fa"], "歌曲"))
        .await
        .unwrap();
    assert_eq!(
        result.items.iter().map(Track::host_id).collect::<Vec<_>>(),
        ["tr-fa-1", "tr-fb-1", "tr-fa-2", "tr-fa-3"]
    );
    assert_eq!(result.failed, ["fc"]);
    assert_eq!(result.has_more, Some(true));
    assert!(
        fixture
            .catalog
            .search_tracks(search(&["fc"], "歌曲"))
            .await
            .is_err()
    );
    assert_eq!(fixture.platforms.count(Operation::SearchTracks), 3);
}

#[tokio::test]
async fn 快慢平台混合按首个非空结果的宽限期返回并保留失败顺序() {
    let fixture = fixture(all_capabilities(), |platform, operation, _| {
        Box::pin(async move {
            assert_eq!(operation, Operation::SearchArtists);
            if platform != "fa" {
                std::future::pending::<()>().await;
            }
            Ok(json!({"items":[artist(&platform)],"total":1,"hasMore":false}))
        })
    })
    .await;
    let request = {
        let catalog = fixture.catalog.clone();
        tokio::spawn(async move {
            catalog
                .search_artists(search(&["fc", "fa", "fb"], "歌手"))
                .await
        })
    };
    until(|| fixture.clock.timers.load(Ordering::Acquire) == 1).await;
    fixture.clock.advance(2499);
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(!request.is_finished());
    fixture.clock.advance(1);
    let result = request.await.unwrap().unwrap();
    assert_eq!(result.page.items, [artist("fa")]);
    assert_eq!(result.failed, ["fc", "fb"]);
    assert_eq!(result.page.total, None);
    // 未完成的是当前页，不能凭空宣称成功平台还有下一页。
    assert!(!result.page.has_more);
    assert!(fixture.catalog.0.foreground.idle());
    assert_eq!(
        fixture.catalog.0.search_background.available_permits(),
        search::MAX_BACKGROUND_SEARCHES - 1
    );
    fixture.catalog.shutdown().await;
}

#[tokio::test]
async fn 首个平台返回空页不启动宽限期且后续非空结果才计时() {
    let release = Arc::new(Semaphore::new(0));
    let fixture = fixture(all_capabilities(), {
        let release = release.clone();
        move |platform, operation, _| {
            let release = release.clone();
            Box::pin(async move {
                assert_eq!(operation, Operation::SearchArtists);
                match platform.as_str() {
                    "fa" => Ok(json!({"items":[],"total":0,"hasMore":false})),
                    "fc" => std::future::pending().await,
                    _ => {
                        let _released = release.acquire().await.unwrap();
                        Ok(json!({"items":[artist(&platform)],"total":1,"hasMore":true}))
                    }
                }
            })
        }
    })
    .await;
    let request = {
        let catalog = fixture.catalog.clone();
        tokio::spawn(async move {
            catalog
                .search_artists(search(&["fa", "fc", "fb"], "歌手"))
                .await
        })
    };
    until(|| {
        fixture.platforms.count(Operation::SearchArtists) == 3
            && !fixture.catalog.0.work.idle()
            && fixture.catalog.0.cache.waiters(
                "platform/fa/search/artists/600:{\"limit\":20,\"page\":1,\"query\":\"歌手\"}",
            ) == 0
    })
    .await;
    fixture.clock.advance(10_000);
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(!request.is_finished());
    assert_eq!(fixture.clock.timers.load(Ordering::Acquire), 0);
    release.add_permits(1);
    until(|| fixture.clock.timers.load(Ordering::Acquire) == 1).await;
    fixture.clock.advance(2499);
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(!request.is_finished());
    fixture.clock.advance(1);
    let result = request.await.unwrap().unwrap();
    assert_eq!(result.page.items, [artist("fb")]);
    assert_eq!(result.failed, ["fc"]);
    assert!(result.page.has_more);
    assert_eq!(fixture.clock.timers.load(Ordering::Acquire), 2);
    fixture.catalog.shutdown().await;
    assert_eq!(
        fixture.catalog.0.search_background.available_permits(),
        search::MAX_BACKGROUND_SEARCHES
    );
}

#[tokio::test]
async fn 失败和一直没有非空结果的平台仍等待整批完成() {
    let release = Arc::new(Semaphore::new(0));
    let fixture = fixture(all_capabilities(), {
        let release = release.clone();
        move |platform, _, _| {
            let release = release.clone();
            Box::pin(async move {
                if platform == "fa" {
                    return Err(CatalogError::upstream("平台失败"));
                }
                let _released = release.acquire().await.unwrap();
                Ok(json!({"items":[],"total":0,"hasMore":false}))
            })
        }
    })
    .await;
    let request = {
        let catalog = fixture.catalog.clone();
        tokio::spawn(async move {
            catalog
                .search_artists(search(&["fa", "fb", "fc"], "歌手"))
                .await
        })
    };
    until(|| fixture.platforms.count(Operation::SearchArtists) == 3).await;
    fixture.clock.advance(10_000);
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(!request.is_finished());
    assert_eq!(fixture.clock.timers.load(Ordering::Acquire), 0);
    release.add_permits(2);
    let result = request.await.unwrap().unwrap();
    assert!(result.page.items.is_empty());
    assert_eq!(result.failed, ["fa"]);
    assert_eq!(fixture.clock.timers.load(Ordering::Acquire), 0);
    assert_eq!(
        fixture.catalog.0.search_background.available_permits(),
        search::MAX_BACKGROUND_SEARCHES
    );
}

#[tokio::test]
async fn 流式搜索不应用宽限期且丢弃后仍取消最后等待者() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let fixture = fixture(all_capabilities(), {
        let dropped = dropped.clone();
        move |platform, _, _| {
            let dropped = dropped.clone();
            Box::pin(async move {
                if platform == "fb" {
                    let _signal = DropSignal(dropped);
                    std::future::pending::<()>().await;
                }
                Ok(page(vec![track(&platform, "one")], false))
            })
        }
    })
    .await;
    let mut progress = fixture
        .catalog
        .search_progress(search(&["fa", "fb"], "歌曲"), SearchKind::Tracks)
        .await
        .unwrap();
    let first = futures_util::StreamExt::next(&mut progress).await.unwrap();
    assert_eq!(first.platform, "fa");
    assert_eq!(first.result.unwrap().items.len(), 1);
    fixture.clock.advance(10_000);
    assert_eq!(fixture.clock.timers.load(Ordering::Acquire), 0);
    assert_eq!(dropped.load(Ordering::Acquire), 0);
    drop(progress);
    until(|| dropped.load(Ordering::Acquire) == 1).await;
    assert!(fixture.catalog.0.foreground.idle());
    assert_eq!(
        fixture.catalog.0.search_background.available_permits(),
        search::MAX_BACKGROUND_SEARCHES
    );
    fixture.catalog.shutdown().await;
}

#[tokio::test]
async fn 宽限到期后慢平台继续写入缓存且第二次搜索直接命中() {
    let release = Arc::new(Semaphore::new(0));
    let fixture = fixture(all_capabilities(), {
        let release = release.clone();
        move |platform, operation, _| {
            let release = release.clone();
            Box::pin(async move {
                assert_eq!(operation, Operation::SearchTracks);
                if platform == "fb" {
                    let _released = release.acquire().await.unwrap();
                }
                Ok(page(vec![track(&platform, "one")], false))
            })
        }
    })
    .await;
    let request = {
        let catalog = fixture.catalog.clone();
        tokio::spawn(async move { catalog.search_tracks(search(&["fa", "fb"], "歌曲")).await })
    };
    until(|| fixture.clock.timers.load(Ordering::Acquire) == 1).await;
    fixture.clock.advance(2500);
    let first = request.await.unwrap().unwrap();
    assert_eq!(
        first.items.iter().map(Track::host_id).collect::<Vec<_>>(),
        ["tr-fa-one"]
    );
    assert_eq!(first.failed, ["fb"]);
    assert!(fixture.catalog.0.foreground.idle());
    let key = "platform/fb/search/tracks/600:{\"limit\":20,\"page\":1,\"query\":\"歌曲\"}";
    assert_eq!(fixture.catalog.0.cache.waiters(key), 1);
    release.add_permits(1);
    until(|| fixture.catalog.0.cache.peek(key).is_some()).await;
    until(|| {
        fixture.catalog.0.search_background.available_permits() == search::MAX_BACKGROUND_SEARCHES
    })
    .await;
    let second = fixture
        .catalog
        .search_tracks(search(&["fa", "fb"], "歌曲"))
        .await
        .unwrap();
    assert_eq!(
        second.items.iter().map(Track::host_id).collect::<Vec<_>>(),
        ["tr-fa-one", "tr-fb-one"]
    );
    assert!(second.failed.is_empty());
    assert_eq!(fixture.platforms.count(Operation::SearchTracks), 2);
    assert!(fixture.catalog.track("tr-fb-one", true).await.is_ok());
}

#[tokio::test]
async fn 客户端在宽限期内取消不会把慢平台转入后台() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let fixture = fixture(all_capabilities(), {
        let dropped = dropped.clone();
        move |platform, _, _| {
            let dropped = dropped.clone();
            Box::pin(async move {
                if platform == "fb" {
                    let _signal = DropSignal(dropped);
                    std::future::pending::<()>().await;
                }
                Ok(page(vec![track(&platform, "one")], false))
            })
        }
    })
    .await;
    let request = {
        let catalog = fixture.catalog.clone();
        tokio::spawn(async move { catalog.search_tracks(search(&["fa", "fb"], "歌曲")).await })
    };
    until(|| fixture.clock.timers.load(Ordering::Acquire) == 1).await;
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    until(|| dropped.load(Ordering::Acquire) == 1).await;
    fixture.clock.advance(2500);
    assert_eq!(fixture.clock.timers.load(Ordering::Acquire), 1);
    assert!(fixture.catalog.0.foreground.idle());
    assert_eq!(
        fixture.catalog.0.search_background.available_permits(),
        search::MAX_BACKGROUND_SEARCHES
    );
    assert!(
        fixture
            .catalog
            .0
            .cache
            .peek("platform/fb/search/tracks/600:{\"limit\":20,\"page\":1,\"query\":\"歌曲\"}",)
            .is_none()
    );
    fixture.catalog.shutdown().await;
}

#[tokio::test]
async fn 退出会回收搜索后台任务并断开未完成平台() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let fixture = fixture(all_capabilities(), {
        let dropped = dropped.clone();
        move |platform, _, _| {
            let dropped = dropped.clone();
            Box::pin(async move {
                if platform == "fb" {
                    let _signal = DropSignal(dropped);
                    std::future::pending::<()>().await;
                }
                Ok(page(vec![track(&platform, "one")], false))
            })
        }
    })
    .await;
    let request = {
        let catalog = fixture.catalog.clone();
        tokio::spawn(async move { catalog.search_tracks(search(&["fa", "fb"], "歌曲")).await })
    };
    until(|| fixture.clock.timers.load(Ordering::Acquire) == 1).await;
    fixture.clock.advance(2500);
    assert_eq!(request.await.unwrap().unwrap().failed, ["fb"]);
    assert_eq!(dropped.load(Ordering::Acquire), 0);
    fixture.catalog.shutdown().await;
    assert_eq!(dropped.load(Ordering::Acquire), 1);
    assert!(fixture.catalog.0.tasks.is_empty());
    assert!(fixture.catalog.0.work.idle());
    assert_eq!(
        fixture.catalog.0.search_background.available_permits(),
        search::MAX_BACKGROUND_SEARCHES
    );
}

#[tokio::test]
async fn 后台搜索到期取消且名额已满时不排队也不占前台许可() {
    for saturated in [false, true] {
        let dropped = Arc::new(AtomicUsize::new(0));
        let fixture = fixture(all_capabilities(), {
            let dropped = dropped.clone();
            move |platform, _, _| {
                let dropped = dropped.clone();
                Box::pin(async move {
                    if platform == "fb" {
                        let _signal = DropSignal(dropped);
                        std::future::pending::<()>().await;
                    }
                    Ok(page(vec![track(&platform, "one")], false))
                })
            }
        })
        .await;
        let reservation = saturated.then(|| {
            fixture
                .catalog
                .0
                .search_background
                .clone()
                .try_acquire_many_owned(u32::try_from(search::MAX_BACKGROUND_SEARCHES).unwrap())
                .unwrap()
        });
        let request = {
            let catalog = fixture.catalog.clone();
            tokio::spawn(async move { catalog.search_tracks(search(&["fa", "fb"], "歌曲")).await })
        };
        until(|| fixture.clock.timers.load(Ordering::Acquire) == 1).await;
        fixture.clock.advance(2500);
        assert_eq!(request.await.unwrap().unwrap().failed, ["fb"]);
        assert!(fixture.catalog.0.foreground.idle());
        if !saturated {
            assert_eq!(dropped.load(Ordering::Acquire), 0);
            fixture.clock.advance(15_000);
        }
        until(|| dropped.load(Ordering::Acquire) == 1).await;
        drop(reservation);
        assert_eq!(
            fixture.catalog.0.search_background.available_permits(),
            search::MAX_BACKGROUND_SEARCHES
        );
        fixture.catalog.shutdown().await;
    }
}

#[tokio::test]
async fn 缺歌手专辑搜索能力只调曲目搜索并保留分页标志() {
    let fixture = fixture(
        vec![PlatformCapability::Track, PlatformCapability::SearchTracks],
        |platform, operation, _| {
            Box::pin(async move {
                assert_eq!(operation, Operation::SearchTracks);
                Ok(page(
                    vec![track(&platform, "1"), track(&platform, "2")],
                    true,
                ))
            })
        },
    )
    .await;
    let artists = fixture
        .catalog
        .search_artists(search(&["fb"], "歌手"))
        .await
        .unwrap();
    assert_eq!(artists.page.items.len(), 1);
    assert_eq!(artists.page.items[0].album_count, Some(2));
    assert!(artists.page.has_more);
    let albums = fixture
        .catalog
        .search_albums(search(&["fb"], "专辑"))
        .await
        .unwrap();
    assert_eq!(albums.page.items.len(), 2);
    assert!(albums.page.has_more);
    assert_eq!(albums.page.total, None);
    assert!(artists.failed.is_empty());
    assert_eq!(fixture.platforms.count(Operation::SearchArtists), 0);
    assert_eq!(fixture.platforms.count(Operation::SearchAlbums), 0);
}

#[tokio::test]
async fn 已声明元数据搜索按平台顺序交错并跨平台歌手去重() {
    let fixture = fixture(all_capabilities(), |platform, operation, _| {
        Box::pin(async move {
            let items = if operation == Operation::SearchArtists {
                vec![
                    json!(ArtistRef {
                        name: "相同歌手".into(),
                        ..artist(&platform)
                    }),
                    json!(ArtistRef {
                        name: format!("{platform}歌手"),
                        ..artist(&platform)
                    }),
                ]
            } else {
                vec![json!(AlbumRef {
                    name: format!("{platform}专辑"),
                    ..album(&platform)
                })]
            };
            Ok(json!({"items":items,"total":2,"hasMore":true}))
        })
    })
    .await;
    let result = fixture
        .catalog
        .search_artists(search(&["fa", "fb"], "歌手"))
        .await
        .unwrap();
    assert_eq!(
        result
            .page
            .items
            .iter()
            .map(|artist| artist.name.as_str())
            .collect::<Vec<_>>(),
        ["相同歌手", "fa歌手", "fb歌手"]
    );
    assert_eq!(result.page.total, None);
    assert!(result.page.has_more);
    assert_eq!(fixture.platforms.count(Operation::SearchTracks), 0);
}

#[tokio::test]
async fn 歌手详情专辑曲目与缺能力回落() {
    let fixture = fixture(
        vec![PlatformCapability::Track, PlatformCapability::SearchTracks],
        |platform, operation, _| {
            Box::pin(async move {
                assert_eq!(operation, Operation::SearchTracks);
                let mut wrong = track(&platform, "wrong");
                wrong.artists[0].name = "歌手翻唱".into();
                wrong.artists[0].id = None;
                Ok(page(
                    vec![wrong, track(&platform, "1"), track(&platform, "2")],
                    false,
                ))
            })
        },
    )
    .await;
    let detail = fixture.catalog.artist(artist("fa")).await.unwrap();
    assert_eq!(detail.artist.id.as_deref(), Some("artist-1"));
    let albums = fixture
        .catalog
        .artist_albums(artist("fa"), 1)
        .await
        .unwrap();
    assert_eq!(albums.items.len(), 2);
    assert!(!albums.has_more);
    let items = fixture
        .catalog
        .artist_tracks(artist("fa"), 10)
        .await
        .unwrap();
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|track| track.name != "歌曲wrong"));
    let result = fixture.catalog.album(album("fa")).await.unwrap();
    assert_eq!(result.items.len(), 2);
    let error = fixture
        .catalog
        .songlists(lxsc_proto::host::CatalogSonglistsRequest {
            platform: "fa".into(),
            sort_id: None,
            tag_id: None,
            page: 1,
        })
        .await
        .err()
        .unwrap();
    assert_eq!(error.protocol().code, ErrorCode::Unsupported);
    assert_eq!(fixture.platforms.count(Operation::Songlists), 0);
}

#[tokio::test]
async fn 完整专辑返回曲目并遵守声明能力() {
    let fixture = fixture(all_capabilities(), |platform, operation, _| {
        Box::pin(async move {
            match operation {
                Operation::Artist => Ok(json!(ArtistResponse {
                    artist: artist(&platform),
                    description: Some("介绍".into()),
                    track_count: Some(2)
                })),
                Operation::ArtistAlbums => {
                    Ok(json!({"items":[album(&platform)],"total":1,"hasMore":false}))
                }
                Operation::Album => {
                    Ok(json!({"album":album(&platform),"items":[track(&platform,"1")]}))
                }
                _ => panic!("不应调其它能力"),
            }
        })
    })
    .await;
    assert_eq!(
        fixture
            .catalog
            .artist(artist("fa"))
            .await
            .unwrap()
            .description
            .as_deref(),
        Some("介绍")
    );
    assert_eq!(
        fixture
            .catalog
            .artist_albums(artist("fa"), 1)
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    let result = fixture.catalog.album(album("fa")).await.unwrap();
    assert!(result.items[0].id.is_some());
    assert!(fixture.catalog.track("tr-fa-1", true).await.is_ok());
}

fn board_page(platform: &str, page: u32, count: u32) -> Value {
    let first = (page - 1) * 2 + 1;
    json!({"items":(first..=count.min(first+1)).map(|key| track(platform,&key.to_string())).collect::<Vec<_>>(),"total":count,"hasMore":page*2<count,"pageSize":2})
}

#[tokio::test]
async fn 整榜按页序拼接落快照并可在重启后回放() {
    let fixture = fixture(all_capabilities(), |platform, operation, input| {
        Box::pin(async move {
            match operation {
                Operation::Boards => Ok(json!({"items":[{"id":"top-a-b","name":"榜单"}]})),
                Operation::BoardTracks => Ok(board_page(
                    &platform,
                    input["page"].as_u64().unwrap() as u32,
                    5,
                )),
                _ => panic!("不应调用其它平台接口"),
            }
        })
    })
    .await;
    let result = fixture.catalog.board("lb-fa-top-a-b").await.unwrap();
    assert_eq!(
        result
            .items
            .iter()
            .map(|track| track.key.as_str())
            .collect::<Vec<_>>(),
        ["1", "2", "3", "4", "5"]
    );
    assert_eq!(result.board.track_count, 5);
    assert_eq!(result.board.duration_ms, 500_000);
    assert_eq!(fixture.platforms.count(Operation::BoardTracks), 3);
    assert_eq!(
        fixture.catalog.board("lb-fa-top-a-b").await.unwrap(),
        result
    );
    let snapshots = fixture
        .db
        .board_snapshots_at(fixture.clock.now_ms())
        .await
        .unwrap();
    assert_eq!(snapshots.len(), 1);
    assert_eq!(snapshots[0].track_ids.len(), 5);
    assert_eq!(snapshots[0].content_hash.len(), 64);
    let db = Db::open(fixture._dir.path()).await.unwrap();
    let restored = db
        .board_snapshot_tracks("lb-fa-top-a-b", fixture.clock.now_ms() + 6 * 24 * 3_600_000)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(restored.1, result.items);
    assert!(
        db.board_snapshot_tracks("lb-fa-top-a-b", fixture.clock.now_ms() + 8 * 24 * 3_600_000)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn 空榜不缓存不落快照并立即允许重试() {
    let empty = Arc::new(AtomicUsize::new(1));
    let fixture = fixture(all_capabilities(), {
        let empty = empty.clone(); move |platform, operation, _| { let empty = empty.clone(); Box::pin(async move { match operation {
            Operation::Boards => Ok(json!({"items":[{"id":"top","name":"榜单"}]})),
            Operation::BoardTracks => if empty.load(Ordering::Acquire) == 1 { Ok(json!({"items":[],"total":0,"hasMore":false,"pageSize":0})) } else { Ok(json!({"items":[track(&platform,"1")],"total":1,"hasMore":false,"pageSize":0})) },
            _ => panic!("错误调用"),
        } }) }
    }).await;
    assert_eq!(
        fixture
            .catalog
            .board("lb-fa-top")
            .await
            .err()
            .unwrap()
            .protocol()
            .code,
        ErrorCode::Unavailable
    );
    assert!(
        fixture
            .db
            .board_snapshots_at(fixture.clock.now_ms())
            .await
            .unwrap()
            .is_empty()
    );
    empty.store(0, Ordering::Release);
    assert_eq!(
        fixture
            .catalog
            .board("lb-fa-top")
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    assert_eq!(fixture.platforms.count(Operation::BoardTracks), 2);
}

#[tokio::test]
async fn 旧快照先返回刷新失败冷却不影响读取() {
    let failure = Arc::new(AtomicUsize::new(0));
    let fixture = fixture(all_capabilities(), {
        let failure = failure.clone();
        move |platform, operation, input| {
            let failure = failure.clone();
            Box::pin(async move {
                match operation {
                    Operation::Boards => Ok(json!({"items":[{"id":"top","name":"榜单"}]})),
                    Operation::BoardTracks if failure.load(Ordering::Acquire) != 0 => {
                        Err(CatalogError::upstream("临时失败"))
                    }
                    Operation::BoardTracks => Ok(board_page(
                        &platform,
                        input["page"].as_u64().unwrap() as u32,
                        2,
                    )),
                    _ => panic!("错误调用"),
                }
            })
        }
    })
    .await;
    let first = fixture.catalog.board("lb-fa-top").await.unwrap();
    fixture.clock.advance(31 * 60_000);
    failure.store(1, Ordering::Release);
    assert_eq!(fixture.catalog.board("lb-fa-top").await.unwrap(), first);
    until(|| {
        fixture
            .catalog
            .0
            .warm
            .lock()
            .unwrap()
            .failures
            .contains_key("lb-fa-top")
    })
    .await;
    let count = fixture.platforms.count(Operation::BoardTracks);
    assert_eq!(fixture.catalog.board("lb-fa-top").await.unwrap(), first);
    tokio::task::yield_now().await;
    assert_eq!(fixture.platforms.count(Operation::BoardTracks), count);
    fixture.catalog.shutdown().await;
}

#[tokio::test]
async fn 管理员隐藏榜单阻止列表详情与预热() {
    let fixture = fixture(all_capabilities(), |_platform, operation, _| {
        Box::pin(async move {
            assert_eq!(operation, Operation::Boards);
            Ok(json!({"items":[{"id":"top","name":"榜单"}]}))
        })
    })
    .await;
    fixture
        .settings
        .0
        .lock()
        .unwrap()
        .board_selections
        .insert("fa".into(), Vec::new());
    assert!(
        fixture
            .catalog
            .boards(Some("fa"))
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert_eq!(
        fixture
            .catalog
            .board("lb-fa-top")
            .await
            .err()
            .unwrap()
            .protocol()
            .code,
        ErrorCode::NotFound
    );
    assert_eq!(fixture.platforms.count(Operation::BoardTracks), 0);
    fixture.settings.0.lock().unwrap().show_boards = false;
    assert!(fixture.catalog.boards(None).await.unwrap().items.is_empty());
}

#[test]
fn 榜单拼接拒绝变化空页重复页且按容量处理过滤曲目() {
    fn response(keys: &[&str], total: Option<u64>, more: bool) -> BoardTracksResponse {
        BoardTracksResponse {
            page: Page {
                items: keys.iter().map(|key| hosted(track("fa", key))).collect(),
                total,
                has_more: more,
            },
            page_size: 2,
        }
    }
    let mut accumulator = boards::BoardAccumulator::default();
    accumulator.add(1, response(&["1"], Some(5), true)).unwrap();
    accumulator.add(2, response(&["2"], Some(5), true)).unwrap();
    accumulator
        .add(3, response(&["3"], Some(5), false))
        .unwrap();
    assert!(accumulator.complete);
    assert_eq!(accumulator.items.len(), 3);
    for second in [
        response(&[], Some(5), true),
        response(&["1"], Some(5), true),
        response(&["2"], Some(6), true),
    ] {
        let mut accumulator = boards::BoardAccumulator::default();
        accumulator.add(1, response(&["1"], Some(5), true)).unwrap();
        assert!(accumulator.add(2, second).is_err());
    }
}

struct Source {
    lyric: Option<Lyrics>,
    pic: Option<String>,
    calls: Arc<AtomicUsize>,
}
#[async_trait]
impl SourceMetadata for Source {
    async fn lyric(&self, track: &Track) -> Result<Option<Lyrics>, PluginError> {
        assert!(track.id.is_some() && track.extra.is_some());
        self.calls.fetch_add(1, Ordering::AcqRel);
        Ok(self.lyric.clone())
    }
    async fn pic(&self, track: &Track) -> Result<Option<String>, PluginError> {
        assert!(track.extra.is_some());
        self.calls.fetch_add(1, Ordering::AcqRel);
        Ok(self.pic.clone())
    }
}
struct CustomHttp {
    calls: Arc<AtomicUsize>,
}
#[async_trait]
impl MetadataHttp for CustomHttp {
    async fn get(
        &self,
        url: &str,
        headers: HeaderMap,
    ) -> Result<Option<MetadataHttpResponse>, PluginError> {
        self.calls.fetch_add(1, Ordering::AcqRel);
        assert_eq!(
            headers[::http::header::ACCEPT],
            "application/json, text/plain, application/x-lrc"
        );
        assert_eq!(headers[::http::header::ACCEPT_ENCODING], "identity");
        let parsed = url::Url::parse(url).unwrap();
        assert_eq!(parsed.host_str(), Some("api.lrc.cx"));
        let pairs = parsed.query_pairs().into_owned().collect::<HashMap<_, _>>();
        assert!(pairs.contains_key("title") && pairs.contains_key("artist"));
        Ok(Some(MetadataHttpResponse {
            status: 200,
            content_type: Some("application/json".into()),
            body: serde_json::to_vec(&lyrics("自定义歌词")).unwrap(),
        }))
    }
}

#[tokio::test]
async fn 歌词平台优先缓存只读与过期不联网() {
    let fixture = fixture(all_capabilities(), ordinary_handler).await;
    fixture.catalog.track("tr-fa-1", false).await.unwrap();
    assert!(fixture.catalog.lyric("tr-fa-1", true).await.is_err());
    assert_eq!(fixture.platforms.count(Operation::Lyric), 0);
    assert_eq!(
        fixture.catalog.lyric("tr-fa-1", false).await.unwrap(),
        lyrics("平台歌词")
    );
    assert_eq!(
        fixture.catalog.lyric("tr-fa-1", true).await.unwrap(),
        lyrics("平台歌词")
    );
    assert_eq!(fixture.platforms.count(Operation::Lyric), 1);
    fixture.clock.advance(6 * 3_600_000);
    assert!(fixture.catalog.lyric("tr-fa-1", true).await.is_err());
    assert_eq!(fixture.platforms.count(Operation::Lyric), 1);
}

#[tokio::test]
async fn 歌词空平台回落音源再回落安全自定义接口() {
    let fixture = fixture(all_capabilities(), |platform, operation, input| {
        Box::pin(async move {
            match operation {
                Operation::Track => Ok(json!(track(&platform, input["key"].as_str().unwrap()))),
                Operation::Lyric => Ok(json!(Lyrics {
                    lyric: "[ti:歌名]".into(),
                    tlyric: None,
                    rlyric: None,
                    lxlyric: None
                })),
                _ => panic!("错误调用"),
            }
        })
    })
    .await;
    let source_calls = Arc::new(AtomicUsize::new(0));
    let custom_calls = Arc::new(AtomicUsize::new(0));
    fixture.catalog.set_source_metadata(Arc::new(Source {
        lyric: Some(lyrics("音源歌词")),
        pic: None,
        calls: source_calls.clone(),
    }));
    fixture.catalog.set_metadata_http(Arc::new(CustomHttp {
        calls: custom_calls.clone(),
    }));
    assert_eq!(
        fixture.catalog.lyric("tr-fa-1", false).await.unwrap(),
        lyrics("音源歌词")
    );
    assert_eq!(custom_calls.load(Ordering::Acquire), 0);
    fixture.catalog.set_source_metadata(Arc::new(Source {
        lyric: None,
        pic: None,
        calls: source_calls.clone(),
    }));
    assert!(fixture.catalog.lyric("tr-fa-1", true).await.is_err());
    assert_eq!(
        fixture.catalog.lyric("tr-fa-1", false).await.unwrap(),
        lyrics("自定义歌词")
    );
    assert_eq!(custom_calls.load(Ordering::Acquire), 1);
    assert_eq!(fixture.platforms.count(Operation::Lyric), 1); // 平台空正文的失败在三十秒内复用。
}

struct ChangingHttp {
    started: Arc<Notify>,
    release: Arc<Semaphore>,
}
#[async_trait]
impl MetadataHttp for ChangingHttp {
    async fn get(
        &self,
        url: &str,
        _headers: HeaderMap,
    ) -> Result<Option<MetadataHttpResponse>, PluginError> {
        let host = url::Url::parse(url).unwrap().host_str().unwrap().to_owned();
        if host == "api.lrc.cx" {
            self.started.notify_one();
            let _permit = self.release.acquire().await.unwrap();
        }
        Ok(Some(MetadataHttpResponse {
            status: 200,
            content_type: None,
            body: format!("[00:01.00]{host}").into_bytes(),
        }))
    }
}

#[tokio::test]
async fn 自定义配置变更不会被迟到旧歌词污染() {
    let fixture = fixture(
        vec![PlatformCapability::Track, PlatformCapability::SearchTracks],
        ordinary_handler,
    )
    .await;
    let started = Arc::new(Notify::new());
    let release = Arc::new(Semaphore::new(0));
    fixture.catalog.set_metadata_http(Arc::new(ChangingHttp {
        started: started.clone(),
        release: release.clone(),
    }));
    let first = {
        let catalog = fixture.catalog.clone();
        tokio::spawn(async move { catalog.lyric("tr-fa-1", false).await })
    };
    started.notified().await;
    fixture.settings.0.lock().unwrap().custom_lyrics_url = "https://changed.example/lyrics".into();
    assert_eq!(
        fixture.catalog.lyric("tr-fa-1", false).await.unwrap().lyric,
        "[00:01.00]changed.example"
    );
    release.add_permits(1);
    assert!(first.await.unwrap().is_ok());
    assert_eq!(
        fixture.catalog.lyric("tr-fa-1", true).await.unwrap().lyric,
        "[00:01.00]changed.example"
    );
}

#[tokio::test]
async fn 歌词查找拒绝错误版本并优先已见曲目() {
    let fixture = fixture(all_capabilities(), |platform, operation, _| {
        Box::pin(async move {
            match operation {
                Operation::SearchTracks => {
                    let mut wrong = track(&platform, "wrong");
                    wrong.name = "歌曲 (伴奏)".into();
                    let mut correct = track(&platform, "correct");
                    correct.name = "歌曲".into();
                    Ok(page(vec![wrong, correct], false))
                }
                Operation::Lyric => Ok(json!(lyrics("匹配歌词"))),
                _ => panic!("不应取曲目详情"),
            }
        })
    })
    .await;
    let result = fixture.catalog.lyric_find("歌手", "歌曲").await.unwrap();
    assert_eq!(result.track.key, "correct");
    let searches = fixture.platforms.count(Operation::SearchTracks);
    fixture
        .catalog
        .lyric_find(" 歌手 ", " 歌曲 ")
        .await
        .unwrap();
    assert_eq!(fixture.platforms.count(Operation::SearchTracks), searches);
    assert!(!lyrics::matches_lyric_track(
        &result.track,
        "其他歌手",
        "歌曲"
    ));
    assert!(!lyrics::matches_lyric_track(
        &result.track,
        "歌手",
        "歌曲 (伴奏)"
    ));
}

#[tokio::test]
async fn 封面自带平台音源三级回落与自定义双地址() {
    let fixture = fixture(all_capabilities(), |platform, operation, input| {
        Box::pin(async move {
            match operation {
                Operation::Track => {
                    let mut result = track(&platform, input["key"].as_str().unwrap());
                    if result.key == "direct" {
                        result.cover = Some("https://cdn.example/direct.jpg".into());
                    }
                    Ok(json!(result))
                }
                Operation::Pic => {
                    if input["track"]["key"] == "source" {
                        Err(CatalogError::upstream("无图"))
                    } else {
                        assert!(input["track"]["extra"].is_object());
                        Ok(json!({"url":"https://cdn.example/platform.jpg"}))
                    }
                }
                _ => panic!("错误调用"),
            }
        })
    })
    .await;
    let calls = Arc::new(AtomicUsize::new(0));
    fixture.catalog.set_source_metadata(Arc::new(Source {
        lyric: None,
        pic: Some("https://cdn.example/source.jpg".into()),
        calls: calls.clone(),
    }));
    let direct = fixture
        .catalog
        .remote_cover(&CoverTarget::Track {
            track_id: "tr-fa-direct".into(),
        })
        .await
        .unwrap();
    assert_eq!(
        direct.primary.as_deref(),
        Some("https://cdn.example/direct.jpg")
    );
    assert!(direct.fallback.is_some());
    assert_eq!(fixture.platforms.count(Operation::Pic), 0);
    assert_eq!(
        fixture
            .catalog
            .remote_cover(&CoverTarget::Track {
                track_id: "tr-fa-platform".into()
            })
            .await
            .unwrap()
            .primary
            .as_deref(),
        Some("https://cdn.example/platform.jpg")
    );
    assert_eq!(
        fixture
            .catalog
            .remote_cover(&CoverTarget::Track {
                track_id: "tr-fa-source".into()
            })
            .await
            .unwrap()
            .primary
            .as_deref(),
        Some("https://cdn.example/source.jpg")
    );
    assert_eq!(calls.load(Ordering::Acquire), 1);
    assert_eq!(
        fixture
            .catalog
            .remote_cover(&CoverTarget::Board {
                board_id: "lb-fa-top".into()
            })
            .await
            .unwrap(),
        ResolvedCover::default()
    );
}

#[tokio::test]
async fn 专辑与歌手封面不扫描远端完整目录() {
    let fixture = fixture(
        vec![PlatformCapability::Track, PlatformCapability::SearchTracks],
        |_platform, _, _| Box::pin(async { panic!("引用封面不得触发目录扫描") }),
    )
    .await;
    let result = fixture
        .catalog
        .remote_cover(&CoverTarget::Album { album: album("fa") })
        .await
        .unwrap();
    assert!(result.primary.is_none());
    assert!(result.fallback.is_some());
    let result = fixture
        .catalog
        .remote_cover(&CoverTarget::Artist {
            artist: artist("fa"),
        })
        .await
        .unwrap();
    assert!(result.primary.is_none());
    assert!(result.fallback.is_some());
    assert!(fixture.platforms.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn 平台结果缺extra错平台和错误宿主标识都不能缓存() {
    for (name, mut result) in [
        ("extra", track("fa", "1")),
        ("platform", track("fb", "1")),
        ("id", hosted(track("fa", "1"))),
    ] {
        if name == "extra" {
            result.extra = None;
        }
        let fixture = fixture(all_capabilities(), move |_, _, _| {
            let result = result.clone();
            Box::pin(async move { Ok(json!(result)) })
        })
        .await;
        assert_eq!(
            fixture
                .catalog
                .track("tr-fa-1", false)
                .await
                .err()
                .unwrap()
                .protocol()
                .code,
            ErrorCode::Upstream,
            "{name}"
        );
        assert!(fixture.catalog.track("tr-fa-1", true).await.is_err());
    }
}

#[tokio::test]
async fn 搜索交付与业务无需网页提取器且绝不泄漏附带数据() {
    let fixture = fixture(all_capabilities(), ordinary_handler).await;
    for stream in [false, true] {
        let response = http::search_response(
            &fixture.catalog,
            CatalogSearchTracksRequest {
                query: "歌曲".into(),
                platforms: Some(vec!["fa".into()]),
                page: 1,
                limit: 20,
                stream: Some(stream),
            },
            SearchKind::Tracks,
        )
        .await
        .unwrap();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert!(
            value["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|track| track.get("extra").is_none())
        );
        assert_eq!(value["items"][0]["id"], "tr-fa-1");
        assert_eq!(
            value.get("hasMore"),
            (!stream).then_some(&Value::Bool(false))
        );
    }
}

#[tokio::test]
async fn songlist_tags_cache_and_unsupported_capability_fallback() {
    let supported = fixture(
        vec![
            PlatformCapability::SearchTracks,
            PlatformCapability::Track,
            PlatformCapability::SonglistTags,
        ],
        move |_, operation, _| {
            Box::pin(async move {
                assert_eq!(operation, Operation::SonglistTags);
                Ok(json!({"sorts":[{"id":"hot","name":"最热"}],"hotTags":[],"categories":[]}))
            })
        },
    )
    .await;
    let request = CatalogSonglistTagsRequest {
        platform: "fa".into(),
    };
    let first = supported
        .catalog
        .songlist_tags(request.clone())
        .await
        .unwrap();
    let second = supported.catalog.songlist_tags(request).await.unwrap();
    assert_eq!(first.sorts, second.sorts);
    assert_eq!(supported.platforms.count(Operation::SonglistTags), 1);

    let unsupported = fixture(
        vec![PlatformCapability::SearchTracks, PlatformCapability::Track],
        ordinary_handler,
    )
    .await;
    let empty = unsupported
        .catalog
        .songlist_tags(CatalogSonglistTagsRequest {
            platform: "fa".into(),
        })
        .await
        .unwrap();
    assert!(empty.sorts.is_empty() && empty.hot_tags.is_empty() && empty.categories.is_empty());
    assert_eq!(unsupported.platforms.count(Operation::SonglistTags), 0);
}

#[tokio::test]
async fn 资料库本地搜索在用户可读集合内计算总数与分页() {
    let fixture = fixture(all_capabilities(), ordinary_handler).await;
    fixture
        .db
        .upsert_tracks(
            (1..=4)
                .map(|key| hosted(track("fa", &key.to_string())))
                .collect(),
        )
        .await
        .unwrap();
    let ids = vec!["tr-fa-3".into(), "tr-fa-4".into()];
    let first = fixture
        .catalog
        .local_search_in(&ids, "歌曲", 1, 0)
        .await
        .unwrap();
    let second = fixture
        .catalog
        .local_search_in(&ids, "歌曲", 1, 1)
        .await
        .unwrap();
    assert_eq!(first.total, Some(2));
    let fast = fixture
        .catalog
        .local_search_in_fast(&ids, "歌曲", 1, 0, false)
        .await
        .unwrap();
    assert!(fast.has_more);
    assert_eq!(fast.total, None);
    assert!(first.has_more);
    assert!(!second.has_more);
    assert_eq!(
        first
            .items
            .iter()
            .chain(&second.items)
            .map(|track| track.key.as_str())
            .collect::<Vec<_>>(),
        ["3", "4"]
    );
    assert_eq!(
        fixture
            .catalog
            .local_search_in(&[], "", 20, 0)
            .await
            .unwrap()
            .total,
        Some(0)
    );
    assert_eq!(fixture.platforms.count(Operation::SearchTracks), 0);
}

#[tokio::test]
async fn 聚合交付不会缩短早完成平台的一小时写入窗口() {
    let started = Arc::new(Notify::new());
    let release = Arc::new(Semaphore::new(0));
    let fixture = fixture(all_capabilities(), {
        let (started, release) = (started.clone(), release.clone());
        move |platform, operation, _| {
            let (started, release) = (started.clone(), release.clone());
            Box::pin(async move {
                assert_eq!(operation, Operation::SearchTracks);
                if platform == "fb" {
                    started.notify_one();
                    let _permit = release.acquire().await.unwrap();
                    return Err(CatalogError::upstream("慢平台失败"));
                }
                Ok(page(vec![track(&platform, "one")], false))
            })
        }
    })
    .await;
    let request = {
        let catalog = fixture.catalog.clone();
        tokio::spawn(async move { catalog.search_tracks(search(&["fa", "fb"], "歌曲")).await })
    };
    started.notified().await;
    timeout(Duration::from_secs(3), async {
        while fixture
            .db
            .catalog_tracks_at(vec!["tr-fa-one".into()], fixture.clock.now_ms())
            .await
            .unwrap()
            .is_empty()
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    fixture.clock.advance(59 * 60_000);
    release.add_permits(1);
    assert_eq!(request.await.unwrap().unwrap().items.len(), 1);
    fixture.clock.advance(2 * 60_000);
    assert!(fixture.catalog.track("tr-fa-one", true).await.is_ok());
}

#[tokio::test]
async fn 旧榜单刷新时也更新目录名称与内容版本() {
    let name = Arc::new(Mutex::new("旧榜单名".to_owned()));
    let fixture = fixture(all_capabilities(), {
        let name = name.clone();
        move |platform, operation, _| {
            let name = name.clone();
            Box::pin(async move {
                match operation {
                    Operation::Boards => Ok(json!({"items":[{"id":"top","name":name.lock().unwrap().clone()}]})),
                    Operation::BoardTracks => Ok(json!({"items":[track(&platform,"1")],"total":1,"hasMore":false,"pageSize":0})),
                    _ => panic!("不应调其它能力"),
                }
            })
        }
    }).await;
    let first = fixture.catalog.board("lb-fa-top").await.unwrap();
    *name.lock().unwrap() = "新榜单名".into();
    fixture.clock.advance(31 * 60_000);
    assert_eq!(
        fixture.catalog.board("lb-fa-top").await.unwrap().board.name,
        first.board.name
    );
    timeout(Duration::from_secs(3), async {
        while fixture
            .db
            .board_snapshots_at(fixture.clock.now_ms())
            .await
            .unwrap()[0]
            .name
            != "新榜单名"
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let refreshed = fixture.catalog.board("lb-fa-top").await.unwrap();
    assert_eq!(refreshed.board.name, "新榜单名");
    assert!(refreshed.board.updated_at > first.board.updated_at);
    fixture.catalog.shutdown().await;
}

#[tokio::test]
async fn 空专辑不能以成功结果缓存半小时() {
    let empty = Arc::new(AtomicUsize::new(1));
    let fixture = fixture(all_capabilities(), {
        let empty = empty.clone();
        move |platform, operation, _| {
            let empty = empty.clone();
            Box::pin(async move {
                assert_eq!(operation, Operation::Album);
                let items = if empty.load(Ordering::Acquire) == 1 {
                    Vec::new()
                } else {
                    vec![track(&platform, "1")]
                };
                Ok(json!({"album":album(&platform),"items":items}))
            })
        }
    })
    .await;
    assert_eq!(
        fixture
            .catalog
            .album(album("fa"))
            .await
            .unwrap_err()
            .protocol()
            .code,
        ErrorCode::Unavailable
    );
    empty.store(0, Ordering::Release);
    assert_eq!(
        fixture
            .catalog
            .album(album("fa"))
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    assert_eq!(fixture.platforms.count(Operation::Album), 2);
}

#[tokio::test]
async fn 全文检索键在数据库整理后仍对应原曲目() {
    let fixture = fixture(all_capabilities(), ordinary_handler).await;
    fixture
        .db
        .upsert_tracks(
            (1..=3)
                .map(|key| hosted(track("fa", &key.to_string())))
                .collect(),
        )
        .await
        .unwrap();
    fixture
        .db
        .main_write(|conn| {
            conn.execute("DELETE FROM tracks WHERE id='tr-fa-2'", [])?;
            conn.execute_batch("VACUUM")?;
            Ok(())
        })
        .await
        .unwrap();
    fixture
        .db
        .upsert_tracks(vec![hosted(track("fa", "4"))])
        .await
        .unwrap();
    for key in ["1", "3", "4"] {
        let result = fixture
            .db
            .search_tracks(&format!("歌曲{key}"), 20, 0)
            .await
            .unwrap();
        assert_eq!(result.items.len(), 1);
        assert_eq!(result.items[0].key, key);
    }
    assert!(
        fixture
            .db
            .search_tracks("歌曲2", 20, 0)
            .await
            .unwrap()
            .items
            .is_empty()
    );
}

#[tokio::test]
async fn 快照内容版本稳定且不受长期曲目更新影响() {
    let fixture = fixture(all_capabilities(), ordinary_handler).await;
    let original = hosted(track("fa", "1"));
    let first = fixture
        .db
        .put_board_snapshot(
            "lb-fa-top".into(),
            "榜单".into(),
            vec![original.clone()],
            fixture.clock.now_ms(),
        )
        .await
        .unwrap();
    fixture.clock.advance(8 * 24 * 3_600_000);
    let refreshed = fixture
        .db
        .put_board_snapshot(
            "lb-fa-top".into(),
            "榜单".into(),
            vec![original.clone()],
            fixture.clock.now_ms(),
        )
        .await
        .unwrap();
    assert_eq!(refreshed.updated_at, first.updated_at);
    assert!(refreshed.refreshed_at > first.refreshed_at);
    let mut changed = original.clone();
    changed.name = "后来更新的曲目名称".into();
    fixture
        .db
        .upsert_tracks(vec![changed.clone()])
        .await
        .unwrap();
    let replay = fixture
        .db
        .board_snapshot_tracks("lb-fa-top", fixture.clock.now_ms())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(replay.1, vec![original]);
    fixture.clock.advance(1000);
    let changed_snapshot = fixture
        .db
        .put_board_snapshot(
            "lb-fa-top".into(),
            "榜单".into(),
            vec![changed],
            fixture.clock.now_ms(),
        )
        .await
        .unwrap();
    assert!(changed_snapshot.updated_at > refreshed.updated_at);
    assert_ne!(changed_snapshot.content_hash, refreshed.content_hash);
}

#[tokio::test]
async fn 共享请求异常收尾通知等待者并允许重试() {
    let fixture = fixture(all_capabilities(), ordinary_handler).await;
    let cache = fixture.catalog.0.cache.clone();
    let marker = Arc::new(AtomicUsize::new(0));
    let policy = Policy {
        ttl: Duration::from_secs(30),
        failures: true,
        keep_alive: false,
        deadline: Duration::from_secs(1),
    };
    let first_marker = marker.clone();
    let result = timeout(
        Duration::from_secs(2),
        cache.load("panic".into(), policy, move || async move {
            let value = first_marker.load(Ordering::Acquire);
            assert_ne!(value, 0, "模拟共享任务异常");
            Ok(Fetched::cached(json!(value)))
        }),
    )
    .await
    .unwrap();
    assert_eq!(result.unwrap_err().protocol().code, ErrorCode::Internal);
    marker.store(2, Ordering::Release);
    let result = cache
        .load("panic".into(), policy, move || async move {
            Ok(Fetched::cached(json!(marker.load(Ordering::Acquire))))
        })
        .await
        .unwrap();
    assert_eq!(result, json!(2));
}

#[tokio::test]
async fn 显式空附带数据仍然满足必填与落库协议() {
    let fixture = fixture(all_capabilities(), |platform, _, _| {
        Box::pin(async move {
            let mut result = track(&platform, "1");
            result.extra = Some(Value::Null);
            Ok(json!(result))
        })
    })
    .await;
    let result = fixture.catalog.track("tr-fa-1", false).await.unwrap();
    assert_eq!(result.extra, Some(Value::Null));
    fixture
        .catalog
        .ensure_tracks(&["tr-fa-1".into()])
        .await
        .unwrap();
    assert_eq!(
        fixture.db.search_tracks("", 20, 0).await.unwrap().items[0].extra,
        Some(Value::Null)
    );
}

#[tokio::test]
async fn 换平台入口搜索所有就绪备选而非管理员搜索子集() {
    let fixture = fixture(all_capabilities(), ordinary_handler).await;
    {
        let mut settings = fixture.settings.0.lock().unwrap();
        settings.search_sources = vec!["fa".into()];
        settings.search_sources_configured = true;
    }
    assert_eq!(fixture.catalog.search_platforms().await.unwrap().len(), 1);
    let candidates = fixture
        .catalog
        .cross_candidates(&hosted(track("fa", "1")))
        .await
        .unwrap();
    assert_eq!(
        candidates
            .iter()
            .map(|track| track.platform.as_str())
            .collect::<Vec<_>>(),
        ["fb", "fc"]
    );
    assert!(candidates.iter().all(|track| track.extra.is_some()));
    assert!(
        fixture
            .platforms
            .calls
            .lock()
            .unwrap()
            .iter()
            .all(|(platform, _, _)| platform != "fa")
    );
}

#[tokio::test]
async fn 派生目录重复分页必须在第二页立即失败() {
    let fixture = fixture(
        vec![PlatformCapability::Track, PlatformCapability::SearchTracks],
        |platform, operation, _| {
            Box::pin(async move {
                assert_eq!(operation, Operation::SearchTracks);
                Ok(page(
                    vec![track(&platform, "1"), track(&platform, "2")],
                    true,
                ))
            })
        },
    )
    .await;
    assert!(
        fixture
            .catalog
            .artist_albums(artist("fa"), 1)
            .await
            .is_err()
    );
    assert_eq!(fixture.platforms.count(Operation::SearchTracks), 2);
    assert!(fixture.catalog.album(album("fa")).await.is_err());
    assert_eq!(fixture.platforms.count(Operation::SearchTracks), 4);
}

#[tokio::test]
async fn 可见榜单预热有界并在宿主退出时回收() {
    let active = Arc::new(AtomicUsize::new(0));
    let maximum = Arc::new(AtomicUsize::new(0));
    let fixture = fixture(all_capabilities(), {
        let (active, maximum) = (active.clone(), maximum.clone());
        move |platform, operation, input| {
            let (active, maximum) = (active.clone(), maximum.clone());
            Box::pin(async move {
                if operation == Operation::Boards { return Ok(json!({"items":[{"id":"one","name":"一"},{"id":"two","name":"二"},{"id":"three","name":"三"},{"id":"four","name":"四"}]})); }
                assert_eq!(operation, Operation::BoardTracks);
                let current = active.fetch_add(1, Ordering::AcqRel) + 1;
                maximum.fetch_max(current, Ordering::AcqRel);
                tokio::time::sleep(Duration::from_millis(20)).await;
                active.fetch_sub(1, Ordering::AcqRel);
                Ok(json!({"items":[track(&platform, input["id"].as_str().unwrap())],"total":1,"hasMore":false,"pageSize":0}))
            })
        }
    }).await;
    fixture.catalog.start();
    assert_eq!(
        fixture
            .catalog
            .boards(Some("fa"))
            .await
            .unwrap()
            .items
            .len(),
        4
    );
    timeout(Duration::from_secs(3), async {
        while fixture
            .db
            .board_snapshots_at(fixture.clock.now_ms())
            .await
            .unwrap()
            .len()
            < 4
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!((1..=3).contains(&maximum.load(Ordering::Acquire)));
    fixture.catalog.shutdown().await;
    assert_eq!(active.load(Ordering::Acquire), 0);
}

#[test]
fn 所有平台动作采用协议截止时间() {
    assert_eq!(Operation::SearchTracks.deadline(), Duration::from_secs(15));
    assert_eq!(Operation::SearchArtists.deadline(), Duration::from_secs(15));
    assert_eq!(Operation::SearchAlbums.deadline(), Duration::from_secs(15));
    assert_eq!(Operation::Lyric.deadline(), Duration::from_secs(8));
    for operation in [
        Operation::Track,
        Operation::Boards,
        Operation::BoardTracks,
        Operation::Songlists,
        Operation::Songlist,
        Operation::Artist,
        Operation::ArtistAlbums,
        Operation::Album,
        Operation::Pic,
    ] {
        assert_eq!(operation.deadline(), Duration::from_secs(45));
    }
}
