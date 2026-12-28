use std::collections::HashSet;

use lxsc_proto::{
    AlbumRef, ArtistRef, ConfigureRequest, Empty, ErrorCode, ErrorResponse, HandshakeResponse,
    Lyrics, Manifest, NetworkConfig, PROTOCOL_VERSION, PlatformCapability, PluginIndex, Quality,
    Track, header, host, path, platform, source,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

fn roundtrip<T: DeserializeOwned + Serialize>(wire: Value) -> T {
    let value: T = serde_json::from_value(wire.clone()).expect("示例须符合协议");
    assert_eq!(serde_json::to_value(&value).unwrap(), wire);
    value
}

fn artist() -> Value {
    json!({"platform":"wy","id":"6452","name":"周杰伦","avatar":null,"albumCount":null})
}

fn album() -> Value {
    json!({"platform":"wy","id":"18905","name":"叶惠美","artist":"周杰伦",
        "artistId":null,"cover":null,"publishTime":null,"trackCount":null})
}

fn track() -> Value {
    json!({
        "id":"tr-wy-186016","platform":"wy","key":"186016","name":"晴天",
        "artists":[{"name":"周杰伦","id":"6452"}],"album":{"name":"叶惠美"},
        "durationMs":269000,"cover":null,"qualities":["128k","320k","flac"],
        "extra":{"source":"wy","nested":["保留",null]}
    })
}

fn platform_track() -> Value {
    let mut track = track();
    track.as_object_mut().unwrap().remove("id");
    track
}

#[test]
fn unknown_platform_capabilities_are_compatible_and_songlist_tags_roundtrip() {
    let manifest: Manifest = serde_json::from_value(json!({
        "id":"future","name":"future","version":"1.0.0","kind":"platform","protocol":1,
        "description":"future capability test","entry":{"linux-amd64":"bin/plugin"},"settings":[],
        "platform":{"platforms":[{"id":"fy","name":"future","capabilities":[
            "search.tracks","track","future.cap","future.other","songlist.tags"
        ]}]}
    }))
    .unwrap();
    manifest.validate().unwrap();
    let capabilities = &manifest.platform.as_ref().unwrap().platforms[0].capabilities;
    assert!(capabilities.contains(&PlatformCapability::Unknown));
    assert!(capabilities.contains(&PlatformCapability::SonglistTags));
    assert_eq!(
        serde_json::to_value(PlatformCapability::SonglistTags).unwrap(),
        json!("songlist.tags")
    );
}

#[test]
fn manifest_variants_and_index() {
    let lx = roundtrip::<Manifest>(json!({
        "id":"lx","name":"洛雪音源","version":"0.1.0","kind":"source","protocol":1,
        "description":"运行洛雪音源脚本","homepage":"https://example.invalid/lx",
        "entry":{"linux-amd64":"bin/linux-amd64/lxsc-plugin-lx","linux-arm64":"bin/linux-arm64/lxsc-plugin-lx"},
        "settings":[
            {"key":"apiKey","label":"API 密钥","type":"secret","required":true,"default":null,"help":"说明"},
            {"key":"levels","label":"档次","type":"number","required":false,"default":3,"min":0,"max":100},
            {"key":"edition","label":"模式","type":"select","required":false,"default":"a","options":[{"value":"a","label":"A"}]}
        ],
        "source":{"role":"normal","instances":"multiple","instance":{
            "payload":{"label":"音源脚本","accept":[".js"],"maxBytes":8388608,"urlImport":true},"fields":[]}}
    }));
    lx.validate().unwrap();
    let handshake = roundtrip::<HandshakeResponse>(
        json!({"protocol":1,"id":"lx","version":"0.1.0","kind":"source"}),
    );
    assert_eq!(handshake, HandshakeResponse::from(&lx));
    handshake.validate_against(&lx).unwrap();

    let platform = roundtrip::<Manifest>(json!({
        "id":"musicsdk","name":"平台示例","version":"1.0.0-rc.1+build","kind":"platform","protocol":1,
        "description":"平台元数据","entry":{"linux-amd64":"bin/linux-amd64/platform"},"settings":[],
        "platform":{"platforms":[
            {"id":"wy","name":"网易云","capabilities":["search.tracks","search.artists","search.albums",
                "track","boards","songlists","artist","artist.albums","album","lyric","pic"]},
            {"id":"kw","name":"酷我","capabilities":["search.tracks","track"]}
        ]}
    }));
    platform.validate().unwrap();

    let service = roundtrip::<Manifest>(json!({
        "id":"subsonic","name":"服务示例","version":"1.0.0","kind":"service","protocol":1,
        "description":"协议适配","entry":{"linux-arm64":"bin/linux-arm64/service"},"settings":[],
        "service":{"segment":"subsonic","rootPaths":["/rest","/client/api"],"label":"Subsonic / OpenSubsonic"}
    }));
    service.validate().unwrap();

    let index = roundtrip::<PluginIndex>(json!({"index":1,"plugins":[{
        "id":"lx","kind":"source","name":"洛雪音源","description":"运行洛雪音源脚本",
        "versions":[{"version":"0.1.0","protocol":1,"url":"https://example.invalid/lx.tar.gz",
            "sha256":"0".repeat(64),"size":1234567},
            {"version":"1.0.0","protocol":2,"url":"https://example.invalid/lx-v2.tar.gz",
                "sha256":"f".repeat(64),"size":1234567}]
    }]}));
    index.validate().unwrap();
}

#[test]
fn configure_and_error_discard_unknown_fields_but_keep_unknown_codes() {
    let config = roundtrip::<ConfigureRequest>(json!({
        "settings":{"apiKey":"wire-test-secret"},"network":{
            "proxy":"socks5h://u:proxy-test-secret@127.0.0.1:1080","allowPrivate":false,
            "maxConcurrent":8,"timeoutMs":60000,"maxBodyBytes":67108864}
    }));
    let debug = format!("{config:?}");
    assert!(!debug.contains("wire-test-secret") && !debug.contains("proxy-test-secret"));
    assert_eq!(
        serde_json::to_value(NetworkConfig::default()).unwrap(),
        json!({
            "proxy":null,"allowPrivate":false,"maxConcurrent":8,"timeoutMs":60000,"maxBodyBytes":67108864
        })
    );

    let known = roundtrip::<ErrorResponse>(json!({
        "error":{"code":"rate_limited","message":"稍后重试","retryAfterMs":30000}
    }));
    assert_eq!(known.error.code.http_status(), 429);
    let future =
        json!({"error":{"code":"new_upstream_error","message":"失败","reason":"future_reason"}});
    let unknown = roundtrip::<ErrorResponse>(future.clone());
    assert_eq!(
        unknown.error.code,
        ErrorCode::Unknown("new_upstream_error".into())
    );
    assert_eq!(unknown.error.code.http_status(), 500);
    assert_eq!(unknown.error.reason.as_deref(), Some("future_reason"));
    let mut extended = future.clone();
    extended["optionalFutureField"] = json!([]);
    extended["error"]["optionalFutureField"] = json!({});
    assert_eq!(
        serde_json::to_value(serde_json::from_value::<ErrorResponse>(extended).unwrap()).unwrap(),
        future
    );
    assert_eq!(ErrorCode::Unavailable.http_status(), 503);
    assert_eq!(ErrorCode::Unavailable.playback_prepare_http_status(), 502);
    roundtrip::<Empty>(json!({}));
}

#[test]
fn normalized_models_and_source_operations() {
    let canonical = track();
    let valid = roundtrip::<Track>(canonical.clone());
    valid.validate().unwrap();
    assert_eq!(valid.host_id(), "tr-wy-186016");
    let mut incoming = canonical;
    incoming.as_object_mut().unwrap().remove("id");
    incoming["extra"] = Value::Null;
    let from_platform = roundtrip::<Track>(incoming);
    from_platform.validate_platform_result().unwrap();
    assert_eq!(from_platform.extra, Some(Value::Null));
    assert!(
        serde_json::to_value(valid.without_extra())
            .unwrap()
            .get("extra")
            .is_none()
    );
    roundtrip::<ArtistRef>(artist());
    roundtrip::<AlbumRef>(album());
    roundtrip::<Lyrics>(
        json!({"lyric":"[00:00.00]测试","tlyric":null,"rlyric":null,"lxlyric":null}),
    )
    .validate()
    .unwrap();
    let hires: Quality = serde_json::from_value(json!("hires")).unwrap();
    assert_eq!(hires, Quality::Flac24bit);
    assert_eq!(serde_json::to_value(hires).unwrap(), json!("flac24bit"));
    assert_eq!(Quality::Master.rank(), Quality::AtmosPlus.rank());

    roundtrip::<source::LoadInstanceRequest>(
        json!({"payloadB64":"c2NyaXB0","fields":{"apiKey":"测试"}}),
    );
    roundtrip::<source::LoadInstanceRequest>(json!({"fields":{}}));
    roundtrip::<source::LoadInstanceResponse>(json!({
        "meta":{"name":"示例","description":"测试","version":"1.2.0","author":"作者","homepage":"https://example.invalid"},
        "capabilities":[{"platform":"wy","actions":["musicUrl","lyric","pic"],"qualities":["128k","320k","flac"]}]
    })).validate().unwrap();
    roundtrip::<source::MusicUrlRequest>(json!({"track":track(),"quality":"320k"}));
    roundtrip::<source::MusicUrlResponse>(
        json!({"url":"https://example.invalid/media","quality":"320k"}),
    )
    .validate()
    .unwrap();
    roundtrip::<source::LyricRequest>(json!({"track":track()}));
    roundtrip::<source::PicResponse>(json!({"url":"https://example.invalid/cover"}));
}

#[test]
fn platform_pagination_is_flat_and_optional_ids_are_strings() {
    roundtrip::<platform::SearchTracksRequest>(json!({"query":"晴天","page":1,"limit":10}))
        .validate()
        .unwrap();
    roundtrip::<platform::SearchArtistsResponse>(
        json!({"items":[artist()],"total":1,"hasMore":false}),
    );
    roundtrip::<platform::SearchAlbumsResponse>(
        json!({"items":[album()],"total":null,"hasMore":true}),
    );
    roundtrip::<platform::TrackRequest>(json!({"key":"186016"}))
        .validate()
        .unwrap();
    roundtrip::<platform::BoardsResponse>(
        json!({"items":[{"id":"official-weekly","name":"周榜"}]}),
    );
    let board = roundtrip::<platform::BoardTracksResponse>(json!({
        "items":[platform_track()],"total":null,"hasMore":false,"pageSize":0
    }));
    assert_eq!(board.page.items.len(), 1);
    roundtrip::<platform::SonglistsRequest>(json!({"sortId":null,"tagId":"new","page":1}));
    roundtrip::<platform::SonglistsResponse>(json!({
        "items":[{"id":"p-1","name":"精选","cover":null,"author":"作者","description":"介绍","playCount":100}],
        "total":1,"hasMore":false
    }));
    roundtrip::<platform::SonglistResponse>(json!({
        "items":[platform_track()],"total":1,"hasMore":false,"pageSize":0,
        "info":{"name":"精选","cover":null,"author":null,"description":"介绍"}
    }));
    roundtrip::<platform::ArtistAlbumsRequest>(json!({"artist":artist(),"page":1,"limit":25}));
    roundtrip::<platform::ArtistResponse>(
        json!({"artist":artist(),"description":null,"trackCount":33}),
    );
    roundtrip::<platform::AlbumResponse>(json!({"album":album(),"items":[platform_track()]}));
}

#[test]
fn host_auth_and_library_models() {
    roundtrip::<host::InfoResponse>(json!({
        "version":"0.1.0","protocol":PROTOCOL_VERSION,"serverId":"0".repeat(32),"serverName":"示例"
    }))
    .validate()
    .unwrap();
    roundtrip::<host::SettingsResponse>(json!({
        "defaultQuality":"320k","searchLimit":100,"publicPlaylists":false,"platforms":[{"id":"wy","name":"网易云"}]
    }));
    let secret_token = "a".repeat(32);
    let secret_digest = "b".repeat(64);
    let inputs = [
        json!({"method":"password","username":"示例","password":"测试值"}),
        json!({"method":"subsonic-token","username":"示例","token":secret_token,"salt":"示例盐"}),
        json!({"method":"sha256","username":"示例","digest":secret_digest}),
        json!({"method":"api-key","apiKey":"测试值"}),
    ];
    for input in inputs {
        let auth = roundtrip::<host::AuthVerifyRequest>(input);
        auth.validate().unwrap();
        let debug = format!("{auth:?}");
        assert!(!debug.contains("测试值"));
        assert!(!debug.contains(secret_token.as_str()));
        assert!(!debug.contains(secret_digest.as_str()));
    }
    roundtrip::<host::UserResponse>(json!({"user":{
        "id":1,"name":"示例","isAdmin":false,"quality":"flac","createdAt":1700000000000_i64,"credentialVersion":"a"
    }}));
    roundtrip::<host::CatalogSearchTracksRequest>(
        json!({"query":"晴天","page":1,"limit":10,"stream":false}),
    );
    roundtrip::<host::CatalogSearchTracksResponse>(json!({"items":[],"failed":["wy"]}));
    roundtrip::<host::CatalogSearchTracksResponse>(json!({"items":[],"failed":[],"hasMore":false}));
    let line =
        roundtrip::<host::SearchTracksLine>(json!({"platform":"wy","items":[],"error":null}));
    assert!(!serde_json::to_string(&line).unwrap().contains('\n'));
    roundtrip::<host::SearchTracksLine>(json!({
        "platform":"wy","items":[],"error":{"code":"upstream","message":"平台错误"}
    }));
    roundtrip::<host::PlaylistResponse>(json!({"playlist":{
        "id":"pl-example","ownerId":1,"ownerName":"示例","name":"歌单","comment":null,"public":false,
        "coverId":null,"trackCount":1,"durationMs":123,"createdAt":1700000000000_i64,"updatedAt":1700000000001_i64,
        "revision":3,"trackIds":["tr-wy-186016"]
    }}));
    roundtrip::<host::PlaylistsTracksReplaceRequest>(json!({
        "userId":1,"id":"pl-example","trackIds":["tr-wy-186016"],"expectedRevision":3
    }));
    roundtrip::<host::StarsSetRequest>(json!({"userId":1,"starred":true,"items":[
        {"kind":"track","trackId":"tr-wy-186016"},{"kind":"album","album":album()},
        {"kind":"artist","artist":artist()}
    ]}));
    roundtrip::<host::StarsListResponse>(json!({"items":[
        {"kind":"track","trackId":"tr-wy-186016","createdAt":1700000000000_i64}
    ]}));
    roundtrip::<host::QueueGetResponse>(json!({"queue":null}));
    roundtrip::<host::QueuePutRequest>(json!({"userId":1,"queue":{
        "trackIds":["tr-wy-186016"],"currentId":"tr-wy-186016","positionMs":203,"changedAt":1700000000000_i64,"changedBy":"示例客户端"
    }}));
}

#[test]
fn playback_cover_and_storage() {
    roundtrip::<host::PlaybackReportRequest>(json!({
        "userId":1,"trackId":"tr-wy-186016","event":"played","client":"示例客户端",
        "sessionKey":"session","playedAt":1700000000000_i64,"durationMs":180000
    }));
    roundtrip::<host::PlaybackPrepareRequest>(json!({
        "userId":1,"trackId":"tr-wy-186016","quality":"320k","delivery":"auto","purpose":"stream",
        "record":true,"client":{"name":"示例客户端","session":"session"},"ifRange":"\"etag\""
    }));
    let mut clean_track = track();
    clean_track.as_object_mut().unwrap().remove("extra");
    let mut prepared = json!({
        "ticket":"示例票据","track":clean_track,"media":{"delivery":"redirect","quality":"320k",
        "contentType":"audio/mpeg","length":8123456,"etag":null,"lastModified":null,"digest":"digest"}
    });
    roundtrip::<host::PlaybackPrepareResponse>(prepared.clone());
    prepared["media"]["etag"] = json!("W/\"upstream-etag\"");
    prepared["media"]["lastModified"] = json!("Wed, 21 Oct 2015 07:28:00 GMT");
    roundtrip::<host::PlaybackPrepareResponse>(prepared.clone());
    prepared["media"]["lastModified"] = json!(1700000000000_i64);
    assert!(serde_json::from_value::<host::PlaybackPrepareResponse>(prepared).is_err());
    for target in [
        json!({"trackId":"tr-wy-186016"}),
        json!({"album":album()}),
        json!({"artist":artist()}),
        json!({"playlistId":"pl-test"}),
        json!({"coverId":"abc"}),
        json!({"boardId":"lb-wy-1"}),
    ] {
        roundtrip::<host::CoverPrepareRequest>(json!({"userId":1,"target":target,"size":300}));
    }
    roundtrip::<host::CoverPrepareResponse>(json!({"ticket":"示例票据"}));
    roundtrip::<host::StorageGetResponse>(json!({"items":{"known":null,"json":{"data":[1,2]}}}));
    roundtrip::<host::StoragePutRequest>(
        json!({"items":[{"key":"known","value":null,"ttlMs":100}]}),
    );
    roundtrip::<host::StorageListRequest>(json!({"prefix":"","limit":10}));
    roundtrip::<host::StorageListResponse>(
        json!({"items":[{"key":"known","value":null}],"nextCursor":null}),
    );
}

macro_rules! collect_endpoints {
    ($(($method:ident, $verb:ident, $constant:ident, $request:ident, $response:ident),)*) => {
        const ENDPOINTS: &[(&str, &str, &str)] = &[
            $((stringify!($method), stringify!($verb), path::host::$constant),)*
        ];

        fn assert_endpoint_types() {
            fn assert_contract<T: Serialize + DeserializeOwned>() {}
            $(assert_contract::<host::$request>(); assert_contract::<host::$response>();)*
        }
    };
}

lxsc_proto::for_each_host_endpoint!(collect_endpoints);

#[test]
fn endpoint_macro_covers_contract_and_matches_paths() {
    assert_endpoint_types();
    assert_eq!(ENDPOINTS.len(), 49);
    let mut paths = HashSet::new();
    for &(method, verb, route) in ENDPOINTS {
        assert!(paths.insert(route), "路由重复: {route}");
        assert_eq!(
            method,
            route
                .strip_prefix("/v1/host/")
                .unwrap()
                .replace(['/', '-'], "_")
        );
        assert_eq!(
            verb,
            if matches!(method, "info" | "settings") {
                "GET"
            } else {
                "POST"
            }
        );
    }
    assert_eq!(path::HANDSHAKE, "/v1/handshake");
    assert_eq!(
        path::source::MUSIC_URL,
        "/v1/source/instances/{handle}/music-url"
    );
    assert_eq!(
        path::platform::ARTIST_ALBUMS,
        "/v1/platform/{platform}/artist/albums"
    );
    assert_eq!(header::DEADLINE_MS, "x-lxsc-deadline-ms");
    assert_eq!(header::DELIVER_DISPOSITION, "x-lxsc-deliver-disposition");
}
