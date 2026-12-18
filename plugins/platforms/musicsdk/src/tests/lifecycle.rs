//! 调用闸、并行、取消、截止时间与无缓存无重试的真实 HTTP 验证。
use super::*;
use lxsc_jsrt::CancellationToken;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 五平台搜索通过同一个有界闸真正并行() {
    let http = Http::new().await;
    let plugin = MusicSdk::default();
    let barrier = Arc::new(tokio::sync::Barrier::new(5));
    let mut tasks = tokio::task::JoinSet::new();
    for platform in PLATFORMS {
        let mut reply = search_reply(platform);
        reply.barrier = Some(barrier.clone());
        http.push(reply);
        let env = environment_with_options(
            &http,
            RuntimeOptions {
                name: format!("parallel-{platform}"),
                gate: plugin.gate.clone(),
                ..RuntimeOptions::default()
            },
        )
        .await;
        plugin.environments[PLATFORMS
            .iter()
            .position(|value| *value == platform)
            .unwrap()]
        .set(env.clone())
        .unwrap_or_else(|_| panic!("环境已存在"));
        tasks.spawn(async move { operation(&env, platform).search_tracks(search()).await });
    }
    // 屏障只在五个真实 HTTP 请求都到达后放行；任意串行化都会使本测试超时。
    timeout(Duration::from_secs(5), async {
        while let Some(result) = tasks.join_next().await {
            assert_eq!(result.unwrap().unwrap().items.len(), 1);
        }
    })
    .await
    .expect("五平台搜索被串行化");
    assert_eq!(http.count(), 5);
    // 工作线程先发送结果、再 drop Permit；响应到达不代表跨线程清理已同步结束。
    timeout(Duration::from_secs(2), async {
        while plugin.gate.snapshot().running != 0 {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("完成的调用没有归还配额");
    assert_eq!(plugin.gate.snapshot().running, 0);
    http.drained();
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 同平台并发单曲不会因共享this互相取消() {
    let http = Http::new().await;
    let env = environment(&http).await;
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    for _ in 0..2 {
        let mut reply = track_reply("kw");
        reply.barrier = Some(barrier.clone());
        http.push(reply);
    }
    let a = operation(&env, "kw");
    let b = operation(&env, "kw");
    let (a, b) = timeout(Duration::from_secs(3), async {
        tokio::join!(
            a.track(TrackRequest { key: "123".into() }),
            b.track(TrackRequest { key: "123".into() })
        )
    })
    .await
    .expect("同平台调用互相取消或串行化");
    assert_eq!(a.unwrap().key, "123");
    assert_eq!(b.unwrap().key, "123");
    http.drained();
}
#[tokio::test]
async fn 五平台业务错误不重试相同搜索也不缓存() {
    for platform in PLATFORMS {
        let http = Http::new().await;
        let env = environment(&http).await;
        http.push(search_reply(platform).error(StatusCode::TOO_MANY_REQUESTS, Some("2")));
        let limited = operation(&env, platform)
            .search_tracks(search())
            .await
            .unwrap_err();
        assert_eq!(limited.code, ErrorCode::RateLimited);
        assert_eq!(limited.retry_after_ms, Some(2000));
        assert_eq!(http.count(), 1);
        http.push(Reply::json("", json!({})));
        assert_eq!(
            operation(&env, platform)
                .search_tracks(search())
                .await
                .unwrap_err()
                .code,
            ErrorCode::Upstream
        );
        assert_eq!(http.count(), 2);
        for _ in 0..2 {
            http.push(search_reply(platform));
            assert_eq!(
                operation(&env, platform)
                    .search_tracks(search())
                    .await
                    .unwrap()
                    .items
                    .len(),
                1
            );
        }
        assert_eq!(http.count(), 4);
        http.drained();
    }
}
#[tokio::test]
async fn 五平台原生业务限流字段不会被解析器改写() {
    let http = Http::new().await;
    let env = environment(&http).await;
    for (platform, body) in [
        ("wy", json!({"code":429})),
        ("tx", json!({"retcode":429})),
        ("tx", json!({"code":0,"req":{"code":429}})),
        ("tx", json!({"code":0,"singer":{"code":429}})),
        ("kw", json!({"code":429})),
        ("kg", json!({"error_code":429})),
        ("kg", json!({"errcode":429})),
        ("kg", json!({"err_code":429})),
        ("mg", json!({"code":"429"})),
        ("mg", json!({"returnCode":"429"})),
    ] {
        http.push(Reply::json("", body).error(StatusCode::OK, Some("2")));
        let error = operation(&env, platform)
            .search_tracks(search())
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::RateLimited);
        assert_eq!(error.retry_after_ms, Some(2000));
    }
    // 普通曲目数据的同名字段不是网关错误码，避免递归扫描造成误分类。
    let mut reply = search_reply("kw");
    let mut body: Value = serde_json::from_slice(&reply.body).unwrap();
    body["data"] = json!({"code":429});
    reply.body = serde_json::to_vec(&body).unwrap();
    http.push(reply);
    assert_eq!(
        operation(&env, "kw")
            .search_tracks(search())
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    assert_eq!(http.count(), 11);
    http.drained();
}
#[tokio::test]
async fn http状态与业务限流正确映射且只发一次请求() {
    for (status, body, expected, retry) in [
        (StatusCode::NOT_FOUND, json!({}), ErrorCode::NotFound, None),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({}),
            ErrorCode::Upstream,
            None,
        ),
        (
            StatusCode::OK,
            json!({"code":429}),
            ErrorCode::RateLimited,
            Some("0.5"),
        ),
        (
            StatusCode::TOO_MANY_REQUESTS,
            json!({}),
            ErrorCode::RateLimited,
            Some("-2"),
        ),
    ] {
        let http = Http::new().await;
        http.push(Reply::json("", body).error(status, retry));
        let env = environment(&http).await;
        let error = operation(&env, "kw")
            .search_tracks(search())
            .await
            .unwrap_err();
        assert_eq!(error.code, expected);
        assert_eq!(
            error.retry_after_ms,
            if retry == Some("0.5") {
                Some(1000)
            } else {
                None
            }
        );
        assert_eq!(http.count(), 1);
        http.drained();
    }
}
#[tokio::test]
async fn retry_after接受原生http日期且保留毫秒语义() {
    let http = Http::new().await;
    let env = environment(&http).await;
    let date: chrono::DateTime<chrono::Utc> =
        (std::time::SystemTime::now() + Duration::from_secs(30)).into();
    let retry = date.format("%a, %d %b %Y %H:%M:%S GMT").to_string();
    http.push(Reply::json("", json!({})).error(StatusCode::TOO_MANY_REQUESTS, Some(&retry)));
    let error = operation(&env, "kw")
        .search_tracks(search())
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::RateLimited);
    assert!((25000..=30000).contains(&error.retry_after_ms.unwrap()));
    assert_eq!(http.count(), 1);
    http.drained();
}
#[tokio::test]
async fn 真正的空单曲结果与错误曲目键分开处理() {
    let http = Http::new().await;
    let env = environment(&http).await;
    http.push(Reply::json(
        "/song/detail",
        json!({"code":200,"songs":[],"privileges":[]}),
    ));
    assert_eq!(
        operation(&env, "wy")
            .track(TrackRequest { key: "123".into() })
            .await
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
    let mut wrong = tx_song();
    wrong["mid"] = json!("456");
    http.push(Reply::json(
        "musicu.fcg",
        json!({"code":0,"req":{"code":0,"data":{"track_info":wrong}}}),
    ));
    assert_eq!(
        operation(&env, "tx")
            .track(TrackRequest { key: "123".into() })
            .await
            .unwrap_err()
            .code,
        ErrorCode::Upstream
    );
    assert_eq!(
        operation(&env, "tx")
            .track(TrackRequest {
                key: "bad/key".into()
            })
            .await
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
    assert_eq!(http.count(), 2);
    http.drained();
}
async fn probe_callbacks(env: &Environment) {
    env.evaluate("callback-probe.js",r#"
        globalThis.callbackCount=0;
        const fetchWithRoute=__host.fetch;
        __host.fetch=(options,callback)=>fetchWithRoute(options,(...args)=>{ callbackCount++; callback(...args); });
        globalThis.probeCallbacks=()=>callbackCount;
    "#,CallOptions::default()).await.unwrap();
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 丢弃平台future关闭http且迟到回调不污染环境() {
    let mut http = Http::new().await;
    let env = environment(&http).await;
    probe_callbacks(&env).await;
    http.push(search_reply("kw").delayed(Duration::from_secs(5)));
    let op = operation(&env, "kw");
    let task = tokio::spawn(async move { op.search_tracks(search()).await });
    http.started().await;
    task.abort();
    let _ = task.await;
    http.cancelled().await;
    assert_eq!(
        env.call("probeCallbacks", vec![], CallOptions::default())
            .await
            .unwrap(),
        0
    );
    assert!(
        !operation(&env, "kw")
            .boards(Empty {})
            .await
            .unwrap()
            .items
            .is_empty()
    );
    http.push(search_reply("kw"));
    operation(&env, "kw").search_tracks(search()).await.unwrap();
    assert_eq!(
        env.call("probeCallbacks", vec![], CallOptions::default())
            .await
            .unwrap(),
        1
    );
    http.drained();
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 调用截止时间中止慢http并可复用环境() {
    let http = Http::new().await;
    let env = environment(&http).await;
    http.push(search_reply("kw").delayed(Duration::from_secs(5)));
    let op = Operation {
        environment: env.clone(),
        platform: "kw".into(),
        options: CallOptions::with_timeout(Duration::from_millis(100)),
    };
    assert_eq!(
        op.search_tracks(search()).await.unwrap_err().code,
        ErrorCode::Timeout
    );
    http.cancelled().await;
    assert!(
        !operation(&env, "wy")
            .boards(Empty {})
            .await
            .unwrap()
            .items
            .is_empty()
    );
    http.drained();
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 取消token沿真实平台调用传导到http() {
    let mut http = Http::new().await;
    let env = environment(&http).await;
    http.push(search_reply("kg").delayed(Duration::from_secs(5)));
    let cancellation = CancellationToken::new();
    let mut op = operation(&env, "kg");
    op.options.cancellation = cancellation.clone();
    let task = tokio::spawn(async move { op.search_tracks(search()).await });
    http.started().await;
    cancellation.cancel();
    assert_eq!(task.await.unwrap().unwrap_err().code, ErrorCode::Timeout);
    http.cancelled().await;
    http.drained();
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 多段专辑http共用原始截止时间不逐步续期() {
    let http = Http::new().await;
    let env = environment(&http).await;
    http.push(
        Reply::json(
            "queryAlbumSong",
            json!({"code":"000000","songList":[mg_info_song("1"),mg_info_song("2")]}),
        )
        .delayed(Duration::from_millis(40)),
    );
    http.push(Reply::json("resource/album/v2.0",json!({"code":"000000","title":"专辑","imgItems":[],"singer":"歌手","opNumItem":{"playNum":0},"totalCount":4})).delayed(Duration::from_millis(40)));
    http.push(
        Reply::json(
            "queryAlbumSong",
            json!({"code":"000000","songList":[mg_info_song("3"),mg_info_song("4")]}),
        )
        .delayed(Duration::from_millis(180)),
    );
    http.push(Reply::json("resource/album/v2.0",json!({"code":"000000","title":"专辑","imgItems":[],"singer":"歌手","opNumItem":{"playNum":0},"totalCount":4})));
    let op = Operation {
        environment: env.clone(),
        platform: "mg".into(),
        options: CallOptions::with_timeout(Duration::from_millis(200)),
    };
    assert_eq!(
        op.album(AlbumRequest {
            album: album_ref("mg")
        })
        .await
        .unwrap_err()
        .code,
        ErrorCode::Timeout
    );
    assert_eq!(http.count(), 3);
    http.cancelled().await;
    assert_eq!(http.state.replies.lock().unwrap().len(), 1); // 最后一段元数据根本不应启动。
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn busy与排队取消不会泄漏调用闸配额() {
    let mut http = Http::new().await;
    let gate = CallGate::new(GateConfig {
        max_running: 1,
        max_queued: 1,
    })
    .unwrap();
    let env = environment_with_options(
        &http,
        RuntimeOptions {
            gate: gate.clone(),
            ..RuntimeOptions::default()
        },
    )
    .await;
    http.push(search_reply("kw").delayed(Duration::from_secs(5)));
    let first = operation(&env, "kw");
    let first = tokio::spawn(async move { first.search_tracks(search()).await });
    http.started().await;
    let second = operation(&env, "wy");
    let second = tokio::spawn(async move { second.boards(Empty {}).await });
    timeout(Duration::from_secs(2), async {
        while gate.snapshot().queued != 1 {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        operation(&env, "tx")
            .boards(Empty {})
            .await
            .unwrap_err()
            .code,
        ErrorCode::Busy
    );
    second.abort();
    let _ = second.await;
    assert_eq!(gate.snapshot().queued, 0);
    first.abort();
    let _ = first.await;
    http.cancelled().await;
    timeout(Duration::from_secs(2), async {
        while gate.snapshot().running != 0 {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        !operation(&env, "wy")
            .boards(Empty {})
            .await
            .unwrap()
            .items
            .is_empty()
    );
    http.drained();
}
#[tokio::test]
async fn 空页非法页码与引用跨平台无需访问上游() {
    let http = Http::new().await;
    let env = environment(&http).await;
    let mut request = search();
    request.limit = 0;
    assert!(
        operation(&env, "wy")
            .search_tracks(request)
            .await
            .unwrap()
            .items
            .is_empty()
    );
    let mut request = search();
    request.page = 0;
    assert_eq!(
        operation(&env, "wy")
            .search_tracks(request)
            .await
            .unwrap_err()
            .code,
        ErrorCode::BadRequest
    );
    let mut request = search();
    request.limit = 1001;
    assert_eq!(
        operation(&env, "wy")
            .search_tracks(request)
            .await
            .unwrap_err()
            .code,
        ErrorCode::BadRequest
    );
    assert_eq!(
        operation(&env, "kg")
            .artist(ArtistRequest {
                artist: artist_ref("wy")
            })
            .await
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
    assert_eq!(
        operation(&env, "tx")
            .album(AlbumRequest {
                album: album_ref("wy")
            })
            .await
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
    assert_eq!(http.count(), 0);
}
