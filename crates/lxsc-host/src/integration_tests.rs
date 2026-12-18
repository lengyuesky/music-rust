//! H1/H3/H7 的跨领域联调：真实状态装配、强类型设置、SQLite 与本地 CONNECT 代理，不访问公网。

use std::{
    io,
    net::Ipv4Addr,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::Result;
use axum::body::to_bytes;
use http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use lxsc_proto::{
    ErrorCode, PlatformSpec, Settings, Track, TrackAlbum, TrackArtist,
    host::{CatalogSearchRequest, CoverTarget},
};
use reqwest::Request;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    task::{JoinHandle, JoinSet},
    time::{Instant, sleep},
};

use crate::{
    AppState,
    catalog::{Catalog, MetadataHttp},
    config::Config,
    coverart::tests::png,
    db::{Db, now_ms},
    media::serve_cover,
    outbound::{OutboundError, RequestOptions},
    plugins::supervisor::{PluginTiming, Supervisor},
    router::RequestRegistry,
    secret::SecretBox,
    settings::DeliveryMode,
};

fn patch(value: Value) -> Settings {
    value.as_object().unwrap().clone()
}

async fn state(data_dir: &Path, proxy: Option<String>) -> Result<AppState> {
    let config = Config {
        data_dir: data_dir.to_owned(),
        admin_password: "integration-admin-password".into(),
        proxy,
        ..Config::default()
    };
    let db = Db::open(data_dir).await?;
    let secret_box = SecretBox::load(data_dir, None)?;
    db.bootstrap_admin(&config.admin_user, &config.admin_password, &secret_box)
        .await?;
    let supervisor = Supervisor::new(
        db.clone(),
        secret_box.clone(),
        data_dir.join("run"),
        config.proxy.clone(),
        config.log_level.clone(),
        PluginTiming::default(),
    );
    AppState::new(
        config,
        db,
        secret_box,
        supervisor,
        RequestRegistry::default(),
    )
    .await
}

async fn remember(state: &AppState, cover: Option<&str>) -> Result<()> {
    let track = Track {
        id: Some("tr-wy-integrated".into()),
        platform: "wy".into(),
        key: "integrated".into(),
        name: "联调歌曲".into(),
        artists: vec![TrackArtist {
            name: "联调歌手".into(),
            id: Some("artist-1".into()),
        }],
        album: Some(TrackAlbum {
            name: "联调专辑".into(),
            id: Some("album-1".into()),
        }),
        duration_ms: 45_000,
        cover: cover.map(str::to_owned),
        qualities: Vec::new(),
        extra: Some(json!({"source":"wy","songmid":"integrated"})),
    };
    state.db.cache_catalog_tracks(vec![track], now_ms()).await
}

#[derive(Clone, Debug)]
struct CapturedRequest {
    target: String,
    path: String,
    head: String,
}

struct Reply {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
    body_delay: Duration,
}

impl Reply {
    fn ok(content_type: &'static str, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: 200,
            content_type,
            body: body.into(),
            body_delay: Duration::ZERO,
        }
    }
}

struct TestProxy {
    url: String,
    requests: Arc<Mutex<Vec<CapturedRequest>>>,
    task: JoinHandle<()>,
}

impl Drop for TestProxy {
    fn drop(&mut self) {
        // 父任务拥有 JoinSet，退出时一起取消所有连接，不能留下延迟写体的分离任务。
        self.task.abort();
    }
}

async fn read_head(io: &mut BufReader<TcpStream>) -> io::Result<String> {
    let mut head = String::new();
    loop {
        let mut line = String::new();
        if io.read_line(&mut line).await? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        head.push_str(&line);
        if line == "\r\n" {
            return Ok(head);
        }
    }
}

async fn proxy(
    reply: impl Fn(&CapturedRequest) -> Reply + Send + Sync + 'static,
) -> Result<TestProxy> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let url = format!("http://{}", listener.local_addr()?);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    let reply = Arc::new(reply);
    let task = tokio::spawn(async move {
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let (stream, _) = accepted.unwrap();
                    let recorded = recorded.clone();
                    let reply = reply.clone();
                    connections.spawn(async move {
                        let result: io::Result<()> = async {
                            let mut io = BufReader::new(stream);
                            let connect = read_head(&mut io).await?;
                            let target = connect.lines().next().unwrap().split_whitespace().nth(1).unwrap().to_owned();
                            io.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").await?;
                            let head = read_head(&mut io).await?;
                            let path = head.lines().next().unwrap().split_whitespace().nth(1).unwrap().to_owned();
                            let request = CapturedRequest { target, path, head };
                            recorded.lock().unwrap().push(request.clone());
                            let response = reply(&request);
                            io.write_all(format!(
                                "HTTP/1.1 {} OK\r\nContent-Type: {}\r\nContent-Length: {}\r\n\r\n",
                                response.status, response.content_type, response.body.len()
                            ).as_bytes()).await?;
                            sleep(response.body_delay).await;
                            io.write_all(&response.body).await?;
                            Ok(())
                        }.await;
                        // 有界下载和总期限测试会主动断开连接，写体失败是预期的取消路径。
                        let _ = result;
                    });
                }
                Some(result) = connections.join_next(), if !connections.is_empty() => {
                    result.unwrap();
                }
            }
        }
    });
    Ok(TestProxy {
        url,
        requests,
        task,
    })
}

#[tokio::test]
async fn 设置校验复用模板解析且曲库即时读取整份新快照() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let state = AppState::for_test(directory.path()).await;
    let old = state.settings.snapshot();
    let defaults = state.catalog.settings().await?;
    let ready = ["fa", "wy", "fb"].map(|id| PlatformSpec {
        id: id.into(),
        name: id.into(),
        capabilities: Vec::new(),
    });
    assert_eq!(defaults.search_platforms(&ready), ["wy", "fa", "fb"]);
    assert_eq!(defaults.board_platforms(&ready), ["wy", "fa", "fb"]);
    assert!(!defaults.search_sources_configured && !defaults.board_sources_configured);
    for key in ["customLyricsURL", "customCoverURL"] {
        for template in [
            "http://1.1.1.1/{unknown}",
            "http://1.1.1.1/%7Bunknown%7D",
            "http://1.1.1.1/?{title}=value",
            "http://{source}.example/metadata",
            "http://127.0.0.1/private",
            "http://10.0.0.1/private",
        ] {
            assert!(crate::template::parse_template(template).is_err());
            assert!(
                state
                    .settings
                    .update(Settings::from_iter([(key.into(), json!(template))]))
                    .await
                    .is_err()
            );
            assert_eq!(*state.settings.snapshot(), *old);
            assert!(state.db.setting(key).await?.is_none());
        }
    }
    state
        .settings
        .update(patch(json!({
            "customLyricsURL":"http://1.1.1.1/lyrics?title={title}",
            "customCoverURL":"http://1.1.1.1/cover?id={trackId}",
            "searchLimit":37, "searchCacheTTL":0, "showBoards":false,
            "boardSources":[], "searchSources":[]
        })))
        .await?;
    let values = state.catalog.settings().await?;
    assert_eq!(values.search_limit, 37);
    assert_eq!(values.search_cache_ttl, 0);
    assert!(!values.show_boards);
    assert!(values.search_sources.is_empty() && values.board_sources.is_empty());
    assert!(values.search_sources_configured && values.board_sources_configured);
    assert!(
        values.search_platforms(&ready).is_empty() && values.board_platforms(&ready).is_empty()
    );
    assert_eq!(
        values.custom_lyrics_url,
        "http://1.1.1.1/lyrics?title={title}"
    );
    assert_eq!(old.search_limit, 20);
    assert!(old.show_boards && !old.is_configured("searchSources"));
    assert!(state.catalog.boards(None).await?.items.is_empty());
    assert_eq!(
        state
            .catalog
            .search_tracks(CatalogSearchRequest {
                query: "联调".into(),
                platforms: None,
                page: 1,
                limit: 0,
            })
            .await
            .unwrap_err()
            .protocol()
            .code,
        ErrorCode::Unavailable
    );
    remember(&state, Some("http://1.1.1.1/original")).await?;
    let target = CoverTarget::Track {
        track_id: "tr-wy-integrated".into(),
    };
    let resolved = state.catalog.remote_cover(&target).await?;
    assert_eq!(resolved.primary.as_deref(), Some("http://1.1.1.1/original"));
    assert_eq!(
        resolved.fallback.as_deref(),
        Some("http://1.1.1.1/cover?id=tr-wy-integrated")
    );
    state
        .settings
        .update(patch(json!({"customLyricsURL":"", "customCoverURL":""})))
        .await?;
    assert!(state.catalog.settings().await?.custom_lyrics_url.is_empty());
    assert!(
        state
            .catalog
            .remote_cover(&target)
            .await?
            .fallback
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn 出站私网开关和封面交付模式无需重启即可双向切换() -> Result<()> {
    let proxy = proxy(|request| {
        if request.path == "/cover" {
            Reply::ok("image/png", png(12, 8).to_vec())
        } else {
            Reply::ok("text/plain", b"private-ok".to_vec())
        }
    })
    .await?;
    let directory = tempfile::tempdir()?;
    let state = state(directory.path(), Some(proxy.url.clone())).await?;
    assert!(!state.settings.snapshot().network_allow_private);
    state
        .settings
        .update(patch(json!({"customCoverURL":""})))
        .await?;
    let private_urls = ["http://127.0.0.1/cover", "http://198.18.0.124/cover"];
    for url in private_urls {
        assert!(matches!(
            state.outbound.validate_url(&url.parse()?).await,
            Err(OutboundError::Network(lxsc_outbound::Error::PrivateAddress))
        ));
    }
    let get_private = || Request::new(Method::GET, "http://127.0.0.1/private".parse().unwrap());
    assert!(matches!(
        state
            .outbound
            .execute(get_private(), RequestOptions::default())
            .await,
        Err(OutboundError::Network(lxsc_outbound::Error::PrivateAddress))
    ));
    remember(&state, Some("http://1.1.1.1/cover")).await?;
    let target = CoverTarget::Track {
        track_id: "tr-wy-integrated".into(),
    };
    let redirect = serve_cover(
        &state,
        1,
        &target,
        Some(4),
        &Method::GET,
        &HeaderMap::new(),
        None,
    )
    .await?;
    assert_eq!(redirect.status(), StatusCode::FOUND);
    assert_eq!(redirect.headers()[header::LOCATION], "http://1.1.1.1/cover");
    assert!(proxy.requests.lock().unwrap().is_empty());

    // 先留下 public 的封面失败结论，再打开开关，必须立即绕过该范围的失败缓存。
    state
        .settings
        .update(patch(json!({"coverMode":"proxy"})))
        .await?;
    for url in private_urls {
        remember(&state, Some(url)).await?;
        let image = serve_cover(
            &state,
            1,
            &target,
            Some(4),
            &Method::GET,
            &HeaderMap::new(),
            None,
        )
        .await?;
        assert_eq!(image.status(), StatusCode::OK);
        assert_eq!(
            image.headers()[header::CACHE_CONTROL],
            "private, no-store, max-age=0"
        );
        assert!(!image.headers().contains_key(header::ETAG));
        assert_eq!(
            to_bytes(image.into_body(), 8 << 20).await?,
            crate::coverart::placeholder(Some(4)).data
        );
    }
    assert!(proxy.requests.lock().unwrap().is_empty());
    state
        .settings
        .update(patch(
            json!({"coverMode":"redirect", "networkAllowPrivate":true}),
        ))
        .await?;
    assert_eq!(state.settings.snapshot().cover_mode, DeliveryMode::Redirect);
    for url in private_urls {
        state.outbound.validate_url(&url.parse()?).await?;
    }
    assert_eq!(
        state
            .outbound
            .execute(get_private(), RequestOptions::default())
            .await?
            .body
            .collect()
            .await?,
        "private-ok"
    );
    remember(&state, Some("http://198.18.0.124/cover")).await?;
    for method in [Method::GET, Method::HEAD] {
        let redirect = serve_cover(
            &state,
            1,
            &target,
            Some(4),
            &method,
            &HeaderMap::new(),
            None,
        )
        .await?;
        assert_eq!(redirect.status(), StatusCode::FOUND);
        assert_eq!(
            redirect.headers()[header::LOCATION],
            "http://198.18.0.124/cover"
        );
        assert!(to_bytes(redirect.into_body(), 100).await?.is_empty());
    }
    // URL 校验与 redirect 不会建立目标连接，唯一的请求来自上面的通用私网抓取。
    assert_eq!(proxy.requests.lock().unwrap().len(), 1);
    state
        .settings
        .update(patch(json!({"coverMode":"proxy"})))
        .await?;
    assert_eq!(state.settings.snapshot().cover_mode, DeliveryMode::Proxy);
    for url in private_urls {
        remember(&state, Some(url)).await?;
        for _ in 0..2 {
            let image = serve_cover(
                &state,
                1,
                &target,
                Some(4),
                &Method::GET,
                &HeaderMap::new(),
                None,
            )
            .await?;
            assert_eq!(image.status(), StatusCode::OK);
            assert_eq!(image.headers()[header::CONTENT_TYPE], "image/png");
            assert!(image.headers().contains_key(header::ETAG));
            let bytes = to_bytes(image.into_body(), 8 << 20).await?;
            let decoded = image::load_from_memory(&bytes)?;
            assert_eq!((decoded.width(), decoded.height()), (4, 3));
            assert_ne!(bytes, crate::coverart::placeholder(Some(4)).data);
        }
    }
    let requests = proxy.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].target, "127.0.0.1:80");
    assert_eq!(requests[0].path, "/private");
    assert_eq!(requests[1].target, "127.0.0.1:80");
    assert_eq!(requests[1].path, "/cover");
    assert_eq!(requests[2].target, "198.18.0.124:80");
    assert_eq!(requests[2].path, "/cover");
    state
        .settings
        .update(patch(
            json!({"coverMode":"redirect", "networkAllowPrivate":false}),
        ))
        .await?;
    for url in private_urls {
        assert!(matches!(
            state.outbound.validate_url(&url.parse()?).await,
            Err(OutboundError::Network(lxsc_outbound::Error::PrivateAddress))
        ));
    }
    assert!(matches!(
        state
            .outbound
            .execute(get_private(), RequestOptions::default())
            .await,
        Err(OutboundError::Network(lxsc_outbound::Error::PrivateAddress))
    ));
    for url in private_urls {
        remember(&state, Some(url)).await?;
        for method in [Method::GET, Method::HEAD] {
            let image = serve_cover(
                &state,
                1,
                &target,
                Some(4),
                &method,
                &HeaderMap::new(),
                None,
            )
            .await?;
            assert_eq!(image.status(), StatusCode::OK);
            assert_eq!(
                image.headers()[header::CACHE_CONTROL],
                "private, no-store, max-age=0"
            );
            assert!(!image.headers().contains_key(header::LOCATION));
            assert!(!image.headers().contains_key(header::ETAG));
            let bytes = to_bytes(image.into_body(), 8 << 20).await?;
            if method == Method::GET {
                assert_eq!(bytes, crate::coverart::placeholder(Some(4)).data);
            } else {
                assert!(bytes.is_empty());
            }
        }
    }
    state
        .settings
        .update(patch(json!({"coverMode":"proxy"})))
        .await?;
    for url in private_urls {
        remember(&state, Some(url)).await?;
        let image = serve_cover(
            &state,
            1,
            &target,
            Some(4),
            &Method::GET,
            &HeaderMap::new(),
            None,
        )
        .await?;
        assert!(!image.headers().contains_key(header::ETAG));
        assert_eq!(
            to_bytes(image.into_body(), 8 << 20).await?,
            crate::coverart::placeholder(Some(4)).data
        );
    }
    state
        .settings
        .update(patch(json!({"coverMode":"redirect"})))
        .await?;
    remember(&state, Some("http://1.1.1.1/cover")).await?;
    let redirect = serve_cover(
        &state,
        1,
        &target,
        None,
        &Method::HEAD,
        &HeaderMap::new(),
        None,
    )
    .await?;
    assert_eq!(redirect.status(), StatusCode::FOUND);
    assert_eq!(proxy.requests.lock().unwrap().len(), requests.len());
    Ok(())
}

#[tokio::test]
async fn 生产装配的自定义歌词安全出口遵循运行时私网开关并隔离数据库缓存() -> Result<()> {
    let proxy = proxy(|request| {
        let lyric = match request.target.as_str() {
            "1.1.1.1:80" => "[00:01.00]真实出口歌词",
            "localhost:80" => "[00:01.00]私网出口歌词",
            _ => panic!("意外歌词目标 {}", request.target),
        };
        Reply::ok("text/plain; charset=utf-8", lyric.as_bytes().to_vec())
    })
    .await?;
    let directory = tempfile::tempdir()?;
    let state = state(directory.path(), Some(proxy.url.clone())).await?;
    assert!(!state.settings.snapshot().network_allow_private);
    remember(&state, None).await?;
    state
        .settings
        .update(patch(json!({
            "customLyricsURL":"http://1.1.1.1/lyrics?title={title}"
        })))
        .await?;
    assert_eq!(
        state.catalog.lyric("tr-wy-integrated", false).await?.lyric,
        "[00:01.00]真实出口歌词"
    );
    let requests = proxy.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].target, "1.1.1.1:80");
    assert!(requests[0].path.starts_with("/lyrics?title="));
    let headers = requests[0].head.to_ascii_lowercase();
    assert!(headers.contains("accept: application/json, text/plain, application/x-lrc\r\n"));
    assert!(headers.contains("accept-encoding: identity\r\n"));
    assert!(!headers.contains("authorization:") && !headers.contains("cookie:"));
    // 主机名通过静态模板校验，但默认 public 策略必须在建立代理连接前拒绝回环地址。
    state
        .settings
        .update(patch(
            json!({"customLyricsURL":"http://localhost/lyrics?title={title}"}),
        ))
        .await?;
    let error = state
        .catalog
        .lyric("tr-wy-integrated", false)
        .await
        .unwrap_err();
    assert_eq!(error.protocol().code, ErrorCode::Upstream);
    assert_eq!(proxy.requests.lock().unwrap().len(), 1);
    state
        .settings
        .update(patch(json!({"networkAllowPrivate":true})))
        .await?;
    assert_eq!(
        state.catalog.lyric("tr-wy-integrated", false).await?.lyric,
        "[00:01.00]私网出口歌词"
    );
    let requests = proxy.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].target, "localhost:80");
    assert!(requests[1].path.starts_with("/lyrics?title="));
    let headers = requests[1].head.to_ascii_lowercase();
    assert!(headers.contains("accept: application/json, text/plain, application/x-lrc\r\n"));
    assert!(headers.contains("accept-encoding: identity\r\n"));
    assert!(!headers.contains("authorization:") && !headers.contains("cookie:"));

    // 新曲库没有内存缓存，沿用生产装配的音源代次；cached_only 成功证明 private 歌词已落库。
    let cold_catalog = Catalog::new(
        state.db.clone(),
        state.supervisor.clone(),
        state.settings.clone(),
        Arc::new(state.outbound.clone()),
        Arc::new(state.sources.clone()),
    );
    assert_eq!(
        cold_catalog.lyric("tr-wy-integrated", true).await?.lyric,
        "[00:01.00]私网出口歌词"
    );
    assert_eq!(proxy.requests.lock().unwrap().len(), requests.len());
    state
        .settings
        .update(patch(json!({"networkAllowPrivate":false})))
        .await?;
    assert_eq!(
        state
            .catalog
            .lyric("tr-wy-integrated", false)
            .await
            .unwrap_err()
            .protocol()
            .code,
        ErrorCode::Upstream
    );
    // 内存与数据库都不能把已成功的 private 歌词当作 public 结果，失败仍不得触碰代理。
    assert_eq!(
        cold_catalog
            .lyric("tr-wy-integrated", true)
            .await
            .unwrap_err()
            .protocol()
            .code,
        ErrorCode::NotFound
    );
    assert_eq!(
        cold_catalog
            .lyric("tr-wy-integrated", false)
            .await
            .unwrap_err()
            .protocol()
            .code,
        ErrorCode::Upstream
    );
    assert_eq!(proxy.requests.lock().unwrap().len(), requests.len());
    Ok(())
}

#[tokio::test]
async fn 歌词安全出口保留状态类型正文并执行体上限和五秒总期限() -> Result<()> {
    let proxy = proxy(|request| match request.path.as_str() {
        "/oversize" => Reply::ok("text/plain", vec![b'x'; 256 * 1024 + 1]),
        "/slow" => Reply {
            body_delay: Duration::from_secs(6),
            ..Reply::ok("text/plain", b"x".to_vec())
        },
        _ => Reply {
            status: 206,
            ..Reply::ok("text/x-lrc", b"[00:01.00]raw".to_vec())
        },
    })
    .await?;
    let directory = tempfile::tempdir()?;
    let state = state(directory.path(), Some(proxy.url.clone())).await?;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::ACCEPT,
        HeaderValue::from_static("application/x-lrc"),
    );
    headers.insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static("identity"),
    );
    let response = MetadataHttp::get(&state.outbound, "http://1.1.1.1/raw", headers.clone())
        .await?
        .unwrap();
    assert_eq!(response.status, 206);
    assert_eq!(response.content_type.as_deref(), Some("text/x-lrc"));
    assert_eq!(response.body, b"[00:01.00]raw");
    assert!(
        MetadataHttp::get(&state.outbound, "http://1.1.1.1/oversize", headers.clone())
            .await
            .is_err()
    );
    let started = Instant::now();
    assert_eq!(
        MetadataHttp::get(&state.outbound, "http://1.1.1.1/slow", headers)
            .await
            .unwrap_err()
            .code,
        ErrorCode::Timeout
    );
    assert!(
        started.elapsed() >= Duration::from_secs(4) && started.elapsed() < Duration::from_secs(7)
    );
    assert_eq!(proxy.requests.lock().unwrap().len(), 3);
    Ok(())
}
