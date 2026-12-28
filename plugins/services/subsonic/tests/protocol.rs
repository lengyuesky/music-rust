//! 驱动真实 axum 路由及完整本地 Unix Socket 宿主，验证客户端协议与 8.1–8.8 翻译。

mod support;

use axum::http::{Method, StatusCode};
use lxsc_proto::{ErrorCode, Lyrics, host::*};
use md5::{Digest as _, Md5};
use serde_json::{Value, json};
use support::{API_KEY, Fixture, PASSWORD, album, artist, track};

#[tokio::test]
async fn 四种客户端认证均转交宿主且携带请求标识() {
    let fixture = Fixture::new().await;
    let encoded = format!("enc:{}", hex::encode(PASSWORD.as_bytes()));
    let token = hex::encode(Md5::digest(format!("{PASSWORD}salt").as_bytes())).to_ascii_uppercase();
    let methods = [
        (vec![("u", "admin"), ("p", PASSWORD)], "password"),
        (vec![("u", "admin"), ("p", &encoded)], "password"),
        (
            vec![("u", "admin"), ("t", &token), ("s", "salt")],
            "subsonic-token",
        ),
        (vec![("apiKey", API_KEY)], "api-key"),
    ];
    for (mut query, method) in methods {
        query.push(("f", "json"));
        fixture
            .request(Method::GET, "ping.view", &query, &[])
            .await
            .ok();
        let call = fixture.calls("auth/verify").pop().unwrap();
        assert_eq!(call.body["method"], method);
        assert_eq!(call.request_id, "req-subsonic-test");
        if method == "password" {
            assert_eq!(call.body["password"], PASSWORD);
        }
    }
    assert!(
        fixture
            .data
            .lock()
            .unwrap()
            .calls
            .iter()
            .all(|call| call.request_id == "req-subsonic-test")
    );
}

#[tokio::test]
async fn 口令错误缺参数冲突认证与非法编码均拒绝() {
    let fixture = Fixture::new().await;
    for (query, code) in [
        (vec![("u", "admin"), ("p", "wrong")], 40),
        (vec![("u", "admin"), ("p", "enc:ff")], 40),
        (vec![("u", "admin"), ("p", "enc:xyz")], 40),
        (vec![("u", "admin"), ("t", "wrong"), ("s", "salt")], 40),
        (vec![("apiKey", "wrong")], 40),
        (vec![("p", PASSWORD)], 10),
        (vec![("u", "admin")], 10),
        (vec![("u", "admin"), ("t", "token")], 10),
        (vec![("apiKey", API_KEY), ("u", "admin")], 43),
    ] {
        let mut query = query;
        query.push(("f", "json"));
        let response = fixture.request(Method::GET, "getUser", &query, &[]).await;
        assert_eq!(response.status, StatusCode::OK);
        response.error(code);
    }
}

#[tokio::test]
async fn 认证限频保留协议外壳并输出向上取整的重试时间() {
    let fixture = Fixture::new().await;
    let response = fixture
        .request(
            Method::GET,
            "getUser",
            &[("u", "limited"), ("p", PASSWORD), ("f", "json")],
            &[],
        )
        .await;
    response.error(0);
    assert_eq!(response.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers["retry-after"], "2");
}

#[tokio::test]
async fn 无认证_ping兼容探测但提供不完整凭据不能绕过验证() {
    let fixture = Fixture::new().await;
    fixture
        .request(Method::GET, "ping.view", &[("f", "json")], &[])
        .await
        .ok();
    assert!(fixture.calls("auth/verify").is_empty());
    fixture
        .request(Method::GET, "ping", &[("f", "json"), ("u", "admin")], &[])
        .await
        .error(10);
}

#[tokio::test]
async fn 查询优先表单回落与重复数组合并保持_go兼容() {
    let fixture = Fixture::new().await;
    let response = fixture
        .request(
            Method::POST,
            "savePlayQueue.view",
            &[
                ("u", "admin"),
                ("p", PASSWORD),
                ("f", "json"),
                ("id", "tr-wy-song-0"),
                ("position", "1250"),
            ],
            &[
                ("p", "wrong"),
                ("id", "tr-wy-song-1"),
                ("id", "tr-wy-song-1"),
                ("position", "9000"),
                ("current", "tr-wy-song-1"),
            ],
        )
        .await;
    response.ok();
    let body = &fixture.calls("queue/put")[0].body;
    assert_eq!(
        body["queue"]["trackIds"],
        json!(["tr-wy-song-0", "tr-wy-song-1", "tr-wy-song-1"])
    );
    assert_eq!(body["queue"]["positionMs"], 1250);
    fixture
        .request(
            Method::POST,
            "ping",
            &[("f", "json"), ("p", "")],
            &[("u", "admin"), ("p", PASSWORD)],
        )
        .await
        .ok();
}

#[tokio::test]
async fn xml默认格式正确转义命名空间属性整数与文本节点() {
    let fixture = Fixture::new().await;
    let response = fixture
        .request(
            Method::GET,
            "getSong.view",
            &[("u", "admin"), ("p", PASSWORD), ("id", "tr-wy-song-0")],
            &[],
        )
        .await;
    let xml = response.text();
    let document = roxmltree::Document::parse(&xml).unwrap();
    let root = document.root_element();
    assert_eq!(
        root.tag_name().namespace(),
        Some("http://subsonic.org/restapi")
    );
    for (name, expected) in [
        ("version", "1.16.1"),
        ("type", "lxsc"),
        ("serverVersion", "9.8.7"),
        ("openSubsonic", "true"),
    ] {
        assert_eq!(root.attribute(name), Some(expected));
    }
    let song = root
        .children()
        .find(|node| node.has_tag_name(("http://subsonic.org/restapi", "song")))
        .unwrap();
    assert_eq!(song.attribute("title"), Some("歌曲<&\"一"));
    assert_eq!(
        song.attribute("duration").unwrap().parse::<u64>().unwrap(),
        1
    );
    assert_eq!(
        response.headers["content-type"],
        "application/xml; charset=utf-8"
    );
    assert_eq!(
        response.headers["content-length"]
            .to_str()
            .unwrap()
            .parse::<usize>()
            .unwrap(),
        response.body.len()
    );
    let lyrics = fixture
        .request(
            Method::GET,
            "getLyrics",
            &[
                ("u", "admin"),
                ("p", PASSWORD),
                ("artist", "歌手"),
                ("title", "歌曲"),
            ],
            &[],
        )
        .await;
    let text = lyrics.text();
    let document = roxmltree::Document::parse(&text).unwrap();
    let lyrics = document
        .descendants()
        .find(|node| node.tag_name().name() == "lyrics")
        .unwrap();
    assert!(lyrics.text().unwrap().contains("第一行<&>"));
}

#[tokio::test]
async fn json与jsonp外壳字段类型稳定且回调名不能注入脚本() {
    let fixture = Fixture::new().await;
    let response = fixture.get("getSong", &[("id", "tr-wy-song-0")]).await;
    let root = response.ok();
    assert!(root["openSubsonic"].is_boolean());
    for key in ["duration", "bitRate", "size", "track", "discNumber"] {
        assert!(root["song"][key].as_u64().is_some(), "{key}");
    }
    for key in ["artists", "albumArtists"] {
        assert!(root["song"][key].is_array());
    }
    let response = fixture
        .request(
            Method::GET,
            "getSong",
            &[
                ("u", "admin"),
                ("p", PASSWORD),
                ("f", "jsonp"),
                ("callback", "app.$receive_1"),
                ("id", "tr-wy-song-0"),
            ],
            &[],
        )
        .await;
    let text = response.text();
    assert!(text.starts_with("app.$receive_1("));
    assert!(text.ends_with(");"));
    assert!(!text.contains('<'));
    let root: Value = serde_json::from_str(
        text.strip_prefix("app.$receive_1(")
            .unwrap()
            .strip_suffix(");")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(root["subsonic-response"]["song"]["duration"], 1);
    for callback in [
        "alert(1)",
        "a;evil",
        "a[0]",
        ".a",
        "a..b",
        "a\nattack",
        "123",
    ] {
        let response = fixture
            .request(
                Method::GET,
                "ping",
                &[("f", "jsonp"), ("callback", callback)],
                &[],
            )
            .await;
        response.error(10);
        assert_eq!(
            response.headers["content-type"],
            "application/json; charset=utf-8"
        );
    }
}

#[tokio::test]
async fn 搜索与曲目详情仅按声明的标准音质估算格式和大小() {
    use lxsc_proto::Quality::{Atmos, AtmosPlus, Dolby, Flac, Flac24bit, K128, K320, Master};

    let fixture = Fixture::new().await;
    fixture.data.lock().unwrap().tracks[0].duration_ms = 34_000;
    for (qualities, bit_rate, suffix, mime) in [
        (
            vec![K128, K320, Atmos, Master],
            320_u64,
            "mp3",
            "audio/mpeg",
        ),
        (vec![Dolby, K128], 128, "mp3", "audio/mpeg"),
        (vec![K320, Flac], 1000, "flac", "audio/flac"),
        (vec![K320, Flac, Master], 1000, "flac", "audio/flac"),
        (vec![Flac24bit, Flac, AtmosPlus], 2304, "flac", "audio/flac"),
        (vec![Atmos, Dolby], 320, "mp3", "audio/mpeg"),
        (vec![], 320, "mp3", "audio/mpeg"),
    ] {
        fixture.data.lock().unwrap().tracks[0].qualities = qualities;
        let search = fixture
            .get("search3", &[("query", "歌曲"), ("songCount", "1")])
            .await
            .ok();
        let detail = fixture.get("getSong", &[("id", "tr-wy-song-0")]).await.ok();
        for song in [&search["searchResult3"]["song"][0], &detail["song"]] {
            assert_eq!(song["bitRate"], bit_rate);
            assert_eq!(song["suffix"], suffix);
            assert_eq!(song["contentType"], mime);
            assert_eq!(song["size"], bit_rate * 125 * 34);
            assert!(
                song["path"]
                    .as_str()
                    .unwrap()
                    .ends_with(&format!(".{suffix}"))
            );
        }
    }
}

#[tokio::test]
async fn 普通用户只能查自己且管理员能查全部用户() {
    let fixture = Fixture::new().await;
    let user = fixture
        .request(
            Method::GET,
            "getUser",
            &[("u", "alice"), ("p", PASSWORD), ("f", "json")],
            &[],
        )
        .await
        .ok();
    assert_eq!(user["user"]["username"], "alice");
    assert_eq!(user["user"]["adminRole"], false);
    assert_eq!(user["user"]["folder"], json!([1]));
    for endpoint in ["getUser", "getUsers"] {
        fixture
            .request(
                Method::GET,
                endpoint,
                &[
                    ("u", "alice"),
                    ("p", PASSWORD),
                    ("f", "json"),
                    ("username", "admin"),
                ],
                &[],
            )
            .await
            .error(50);
    }
    assert_eq!(
        fixture.get("getUsers", &[]).await.ok()["users"]["user"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        fixture.get("getUser", &[("username", "alice")]).await.ok()["user"]["username"],
        "alice"
    );
}

#[tokio::test]
async fn search2与search3空查询按资料库实体独立分页() {
    for endpoint in ["search2", "search3"] {
        let fixture = Fixture::new().await;
        for query in ["", "\"\"", "''"] {
            let root = fixture
                .get(
                    endpoint,
                    &[
                        ("query", query),
                        ("songCount", "2"),
                        ("songOffset", "1"),
                        ("artistCount", "1"),
                        ("artistOffset", "1"),
                        ("albumCount", "1"),
                        ("albumOffset", "2"),
                    ],
                )
                .await
                .ok();
            let result = &root[if endpoint == "search2" {
                "searchResult2"
            } else {
                "searchResult3"
            }];
            assert_eq!(result["song"][0]["id"], "tr-wy-song-1");
            assert_eq!(result["song"].as_array().unwrap().len(), 2);
            assert_eq!(result["artist"][0]["name"], "歌手 2");
            assert_eq!(result["album"][0]["name"], "专辑 2");
        }
        assert!(fixture.calls("catalog/search/tracks").is_empty());
        assert!(fixture.calls("catalog/search/artists").is_empty());
        assert!(fixture.calls("catalog/search/albums").is_empty());
    }
}

#[tokio::test]
async fn 关键词搜索跨页按实际数量分页且平台失败不造成跳项() {
    for endpoint in ["search2", "search3"] {
        let fixture = Fixture::new().await;
        let root = fixture
            .get(
                endpoint,
                &[
                    ("query", "wy：音乐"),
                    ("songCount", "3"),
                    ("songOffset", "3"),
                    ("artistCount", "1"),
                    ("artistOffset", "3"),
                    ("albumCount", "1"),
                    ("albumOffset", "5"),
                ],
            )
            .await
            .ok();
        let result = &root[if endpoint == "search2" {
            "searchResult2"
        } else {
            "searchResult3"
        }];
        assert_eq!(
            result["song"]
                .as_array()
                .unwrap()
                .iter()
                .map(|song| song["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["tr-wy-song-3", "tr-wy-song-4", "tr-wy-song-5"]
        );
        assert_eq!(result["artist"][0]["name"], "歌手 4");
        assert_eq!(result["album"][0]["name"], "专辑 5");
        for path in [
            "catalog/search/tracks",
            "catalog/search/artists",
            "catalog/search/albums",
        ] {
            for call in fixture.calls(path) {
                assert_eq!(call.body["platforms"], json!(["wy"]));
                assert_eq!(call.body["query"], "音乐");
            }
        }
    }
}

#[tokio::test]
async fn 单平台重复搜索按宿主末页标志停止且兼容旧版短页() {
    for (query, expected) in [
        ("wy:短页已结束", vec![1, 1]),
        ("wy:短页仍有后续", vec![1, 2, 1, 2]),
        ("wy:旧版短页", vec![1, 2, 1, 2]),
    ] {
        let fixture = Fixture::new().await;
        {
            let mut data = fixture.data.lock().unwrap();
            data.tracks.truncate(3);
            data.search_limit = 20;
            data.failed_platforms.clear();
        }
        for _ in 0..2 {
            let root = fixture
                .get(
                    "search3",
                    &[
                        ("query", query),
                        ("songCount", "20"),
                        ("artistCount", "0"),
                        ("albumCount", "0"),
                    ],
                )
                .await
                .ok();
            assert_eq!(root["searchResult3"]["song"].as_array().unwrap().len(), 3);
        }
        assert!(fixture.calls("catalog/search/artists").is_empty());
        assert!(fixture.calls("catalog/search/albums").is_empty());
        let mut pages = Vec::new();
        for call in fixture.calls("catalog/search/tracks") {
            assert_eq!(call.body["platforms"], json!(["wy"]));
            assert_eq!(call.body["limit"], 20);
            pages.push(call.body["page"].as_u64().unwrap());
        }
        assert_eq!(pages, expected, "{query}");
    }
}

#[tokio::test]
async fn 零数量不访问相应搜索能力而本地搜索不访问平台() {
    let fixture = Fixture::new().await;
    let root = fixture
        .get(
            "search3",
            &[
                ("query", "音乐"),
                ("songCount", "0"),
                ("albumCount", "0"),
                ("artistCount", "1"),
            ],
        )
        .await
        .ok();
    assert_eq!(root["searchResult3"]["song"], json!([]));
    assert_eq!(root["searchResult3"]["album"], json!([]));
    assert!(fixture.calls("catalog/search/tracks").is_empty());
    assert!(fixture.calls("catalog/search/albums").is_empty());
    let before = fixture.calls("catalog/search/artists").len();
    fixture
        .get(
            "search3",
            &[
                ("query", "音乐"),
                ("songCount", "0"),
                ("albumCount", "0"),
                ("artistCount", "0"),
                ("songOffset", "18446744073709551615"),
            ],
        )
        .await
        .ok();
    assert_eq!(fixture.calls("catalog/search/artists").len(), before);
    let root = fixture
        .get(
            "search3",
            &[
                ("query", "local:歌曲"),
                ("songCount", "1"),
                ("songOffset", "5"),
                ("albumCount", "1"),
                ("albumOffset", "3"),
                ("artistCount", "0"),
            ],
        )
        .await
        .ok();
    assert_eq!(root["searchResult3"]["song"][0]["id"], "tr-wy-song-5");
    assert_eq!(root["searchResult3"]["album"][0]["name"], "专辑 3");
    assert_eq!(fixture.calls("library/search")[0].body["query"], "歌曲");
}

#[tokio::test]
async fn 部分搜索失败返回可用结果而全部失败不能伪装成空库() {
    let fixture = Fixture::new().await;
    let root = fixture.get("search3", &[("query", "半失败")]).await.ok();
    assert_eq!(root["searchResult3"]["artist"], json!([]));
    assert!(!root["searchResult3"]["song"].as_array().unwrap().is_empty());
    let response = fixture.get("search3", &[("query", "故障")]).await;
    response.error(0);
    assert_eq!(response.status, StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn 未实现可选收藏评分不能阻断已有曲库但收藏接口本身必须报错() {
    let fixture = Fixture::new().await;
    fixture.data.lock().unwrap().failures.extend([
        ("stars/list".into(), ErrorCode::Unsupported),
        ("ratings/list".into(), ErrorCode::Unsupported),
    ]);
    fixture.get("search3", &[("query", "音乐")]).await.ok();
    fixture.get("getStarred2", &[]).await.error(0);
}

async fn references(fixture: &Fixture) -> (String, String) {
    let root = fixture
        .get(
            "search3",
            &[
                ("query", "音乐"),
                ("songCount", "0"),
                ("artistCount", "1"),
                ("albumCount", "1"),
            ],
        )
        .await
        .ok();
    (
        root["searchResult3"]["artist"][0]["id"]
            .as_str()
            .unwrap()
            .into(),
        root["searchResult3"]["album"][0]["id"]
            .as_str()
            .unwrap()
            .into(),
    )
}

#[tokio::test]
async fn 歌手专辑短_id跨路由重建并准确还原详情收藏与封面引用() {
    let mut fixture = Fixture::new().await;
    let (artist_id, album_id) = references(&fixture).await;
    assert!(artist_id.starts_with("ar-") && album_id.starts_with("al-"));
    assert_eq!(artist_id.len(), 46);
    assert_eq!(album_id.len(), 46);
    assert!(
        artist_id[3..]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    );
    fixture.app = lxsc_plugin_subsonic::router(fixture.host.clone());
    let root = fixture.get("getArtist", &[("id", &artist_id)]).await.ok();
    assert_eq!(
        root["artist"]["albumCount"],
        root["artist"]["album"].as_array().unwrap().len()
    );
    assert_eq!(
        fixture.calls("catalog/artist")[0].body["artist"],
        serde_json::to_value(artist(0)).unwrap()
    );
    let root = fixture.get("getAlbum", &[("id", &album_id)]).await.ok();
    assert_eq!(
        root["album"]["songCount"],
        root["album"]["song"].as_array().unwrap().len()
    );
    assert!(
        root["album"]["song"]
            .as_array()
            .unwrap()
            .iter()
            .all(|song| song["albumId"] == album_id)
    );
    fixture
        .get(
            "star",
            &[
                ("artistId", &artist_id),
                ("albumId", &album_id),
                ("id", "tr-wy-song-0"),
            ],
        )
        .await
        .ok();
    let stars = &fixture.calls("stars/set")[0].body["items"];
    assert!(
        stars
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["kind"] == "artist" && item["artist"]["id"] == "artist-1")
    );
    assert!(
        stars
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["kind"] == "album" && item["album"]["id"] == "album-0")
    );
    for (id, kind) in [(&artist_id, "artist"), (&album_id, "album")] {
        let response = fixture
            .get("getCoverArt", &[("id", id), ("size", "300")])
            .await;
        assert!(response.body.is_empty());
        assert_eq!(
            response.headers[lxsc_proto::header::DELIVER_COVER],
            "cover-ticket"
        );
        let call = fixture.calls("cover/prepare").pop().unwrap();
        assert!(call.body["target"][kind].is_object());
        assert_eq!(call.body["size"], 300);
    }
    assert!(fixture.calls("storage/put").iter().all(|call| {
        call.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item.get("ttlMs").is_none())
    }));
}

#[tokio::test]
async fn 超长名称与附属元数据更新不改变_id且并发映射写幂等() {
    let fixture = Fixture::new().await;
    fixture.data.lock().unwrap().artists[0].name = "长".repeat(10_000);
    let root = fixture
        .get(
            "search3",
            &[
                ("query", "音乐"),
                ("songCount", "0"),
                ("albumCount", "0"),
                ("artistCount", "1"),
            ],
        )
        .await
        .ok();
    let id = root["searchResult3"]["artist"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(id.len(), 46);
    fixture.data.lock().unwrap().artists[0].album_count = Some(99);
    let (a, b) = tokio::join!(
        fixture.get(
            "search3",
            &[
                ("query", "音乐"),
                ("songCount", "0"),
                ("albumCount", "0"),
                ("artistCount", "1")
            ]
        ),
        fixture.get(
            "search3",
            &[
                ("query", "音乐"),
                ("songCount", "0"),
                ("albumCount", "0"),
                ("artistCount", "1")
            ]
        ),
    );
    for response in [a, b] {
        assert_eq!(response.ok()["searchResult3"]["artist"][0]["id"], id);
    }
    assert_eq!(
        fixture
            .data
            .lock()
            .unwrap()
            .storage
            .keys()
            .filter(|key| key.starts_with("refs/v1/ar-"))
            .count(),
        1
    );
    fixture.get("getArtist", &[("id", &id)]).await.ok();
    assert_eq!(
        fixture.calls("catalog/artist")[0].body["artist"]["name"]
            .as_str()
            .unwrap()
            .chars()
            .count(),
        10_000
    );
}

#[tokio::test]
async fn 无平台原始_id引用仍可持久化反解且损坏映射不能冒充其他实体() {
    let fixture = Fixture::new().await;
    {
        let mut data = fixture.data.lock().unwrap();
        data.artists[0].id = None;
        data.albums[0].id = None;
    }
    let (artist_id, album_id) = references(&fixture).await;
    fixture.get("getArtist", &[("id", &artist_id)]).await.ok();
    fixture.get("star", &[("albumId", &album_id)]).await.ok();
    fixture.data.lock().unwrap().storage.insert(
        format!("refs/v1/{artist_id}"),
        json!({"kind":"artist","artist":artist(4)}),
    );
    fixture
        .get("getArtist", &[("id", &artist_id)])
        .await
        .error(70);
    fixture
        .get("getArtist", &[("id", "ar-short")])
        .await
        .error(70);
    fixture
        .get("getAlbum", &[("id", &artist_id)])
        .await
        .error(70);
}

#[tokio::test]
async fn 歌单_crud空集合重复曲目与实际数量完全一致() {
    let fixture = Fixture::new().await;
    let created = fixture
        .get(
            "createPlaylist",
            &[
                ("name", "新歌单"),
                ("songId", "tr-wy-song-0"),
                ("songId", "tr-wy-song-0"),
                ("songId", "tr-wy-song-1"),
            ],
        )
        .await
        .ok();
    let playlist = &created["playlist"];
    let id = playlist["id"].as_str().unwrap();
    assert_eq!(playlist["songCount"], 3);
    assert_eq!(playlist["entry"].as_array().unwrap().len(), 3);
    fixture
        .get(
            "updatePlaylist",
            &[
                ("playlistId", id),
                ("name", "改名"),
                ("comment", ""),
                ("public", "false"),
                ("songIndexToRemove", "1"),
                ("songIdToAdd", "tr-wy-song-2"),
            ],
        )
        .await
        .ok();
    let playlist = fixture.get("getPlaylist", &[("id", id)]).await.ok()["playlist"].clone();
    assert_eq!(playlist["name"], "改名");
    assert_eq!(playlist["comment"], "");
    assert_eq!(playlist["public"], false);
    assert_eq!(playlist["entry"][0]["id"], "tr-wy-song-2");
    assert!(
        fixture.calls("playlists/tracks/replace")[0].body["expectedRevision"]
            .as_u64()
            .unwrap()
            < 1u64 << 53
    );
    fixture.get("deletePlaylist", &[("id", id)]).await.ok();
    fixture.get("getPlaylist", &[("id", id)]).await.error(70);
    let empty = fixture
        .get("createPlaylist", &[("name", "空歌单")])
        .await
        .ok();
    assert_eq!(empty["playlist"]["songCount"], 0);
    assert_eq!(empty["playlist"]["entry"], json!([]));
}

#[tokio::test]
async fn 榜单摘要不扫歌曲详情整榜只读且版本在路由重建后稳定() {
    let mut fixture = Fixture::new().await;
    let root = fixture.get("getPlaylists", &[]).await.ok();
    let summary = root["playlists"]["playlist"]
        .as_array()
        .unwrap()
        .iter()
        .find(|playlist| playlist["id"] == "lb-wy-hot")
        .unwrap();
    assert_eq!(summary["songCount"], 1);
    assert_eq!(summary["comment"], "在线榜单，只读");
    assert!(fixture.calls("catalog/board").is_empty());
    let first = fixture
        .get("getPlaylist", &[("id", "lb-wy-hot"), ("size", "1")])
        .await
        .ok()["playlist"]
        .clone();
    assert_eq!(first["songCount"], first["entry"].as_array().unwrap().len());
    fixture.app = lxsc_plugin_subsonic::router(fixture.host.clone());
    let root = fixture.get("getPlaylists", &[]).await.ok();
    let summary = root["playlists"]["playlist"]
        .as_array()
        .unwrap()
        .iter()
        .find(|playlist| playlist["id"] == "lb-wy-hot")
        .unwrap();
    for key in ["comment", "created", "changed", "duration", "songCount"] {
        assert_eq!(summary[key], first[key], "{key}");
    }
    for (endpoint, key) in [
        ("createPlaylist", "playlistId"),
        ("updatePlaylist", "playlistId"),
        ("deletePlaylist", "id"),
    ] {
        fixture
            .get(endpoint, &[(key, "lb-wy-hot"), ("name", "不能修改")])
            .await
            .error(50);
    }
    fixture
        .get("getPlaylist", &[("id", "lb-wy-unavailable")])
        .await
        .error(0);
    assert!(fixture.calls("playlists/update").is_empty());
    assert!(fixture.calls("playlists/delete").is_empty());
}

#[tokio::test]
async fn 歌单权限和乐观并发错误不被吞掉且在线歌单分页数量准确() {
    let fixture = Fixture::new().await;
    fixture
        .request(
            Method::GET,
            "getPlaylist",
            &[
                ("u", "alice"),
                ("p", PASSWORD),
                ("f", "json"),
                ("id", "pl-seed"),
            ],
            &[],
        )
        .await
        .ok();
    fixture
        .request(
            Method::GET,
            "updatePlaylist",
            &[
                ("u", "alice"),
                ("p", PASSWORD),
                ("f", "json"),
                ("playlistId", "pl-seed"),
                ("name", "禁止"),
            ],
            &[],
        )
        .await
        .error(50);
    fixture
        .data
        .lock()
        .unwrap()
        .failures
        .insert("playlists/tracks/replace".into(), ErrorCode::Conflict);
    fixture
        .get(
            "updatePlaylist",
            &[
                ("playlistId", "pl-seed"),
                ("songIdToAdd", "tr-wy-song-2"),
                ("name", "不应写入"),
            ],
        )
        .await
        .error(0);
    assert!(fixture.calls("playlists/update").is_empty());
    let playlist = fixture
        .get("getPlaylist", &[("id", "sl-wy-remote")])
        .await
        .ok()["playlist"]
        .clone();
    assert_eq!(playlist["songCount"], 4);
    assert_eq!(playlist["entry"].as_array().unwrap().len(), 4);
    assert_eq!(fixture.calls("catalog/songlist").len(), 2);
}

#[tokio::test]
async fn 收藏取消收藏与零至五星评分均通过宿主并影响返回字段() {
    let fixture = Fixture::new().await;
    let (artist, album) = references(&fixture).await;
    fixture
        .get(
            "star",
            &[
                ("id", "tr-wy-song-0"),
                ("artistId", &artist),
                ("albumId", &album),
            ],
        )
        .await
        .ok();
    fixture
        .get("setRating", &[("id", "tr-wy-song-0"), ("rating", "5")])
        .await
        .ok();
    let song = fixture.get("getSong", &[("id", "tr-wy-song-0")]).await.ok()["song"].clone();
    assert_eq!(song["userRating"], 5);
    assert!(song["starred"].is_string());
    let starred = fixture.get("getStarred2", &[]).await.ok()["starred2"].clone();
    for key in ["song", "album", "artist"] {
        assert_eq!(starred[key].as_array().unwrap().len(), 1);
    }
    fixture
        .get(
            "unstar",
            &[
                ("id", "tr-wy-song-0"),
                ("artistId", &artist),
                ("albumId", &album),
            ],
        )
        .await
        .ok();
    fixture
        .get("setRating", &[("id", "tr-wy-song-0"), ("rating", "0")])
        .await
        .ok();
    let song = fixture.get("getSong", &[("id", "tr-wy-song-0")]).await.ok()["song"].clone();
    assert!(song.get("starred").is_none() && song.get("userRating").is_none());
    fixture
        .get("setRating", &[("id", "tr-wy-song-0"), ("rating", "6")])
        .await
        .error(10);
    fixture.get("star", &[]).await.error(10);
}

#[tokio::test]
async fn 队列保存保留重复顺序位置并为缺失元数据提供完整占位曲目() {
    let fixture = Fixture::new().await;
    assert!(
        fixture
            .get("getPlayQueue", &[])
            .await
            .ok()
            .get("playQueue")
            .is_none()
    );
    fixture
        .get(
            "savePlayQueue",
            &[
                ("id", "tr-wy-song-0"),
                ("id", "tr-wy-song-0"),
                ("id", "tr-wy-missing"),
                ("current", "tr-wy-song-0"),
                ("position", "1250"),
            ],
        )
        .await
        .ok();
    let queue = fixture.get("getPlayQueue", &[]).await.ok()["playQueue"].clone();
    assert_eq!(queue["position"], 1250);
    assert_eq!(queue["entry"].as_array().unwrap().len(), 3);
    assert_eq!(queue["entry"][2]["id"], "tr-wy-missing");
    assert_eq!(queue["entry"][2]["duration"], 0);
    assert!(queue["entry"][2]["artists"].is_array());
    for extra in [
        vec![("id", "tr-wy-song-0"), ("current", "tr-wy-song-1")],
        vec![("position", "-1")],
        vec![("id", "not-a-track")],
    ] {
        fixture.get("savePlayQueue", &extra).await.error(10);
    }
}

#[tokio::test]
async fn scrobble数组分别映射_started与played并保留毫秒时间() {
    let fixture = Fixture::new().await;
    fixture
        .get(
            "scrobble",
            &[
                ("id", "tr-wy-song-0"),
                ("id", "tr-wy-song-1"),
                ("submission", "false"),
            ],
        )
        .await
        .ok();
    let now = fixture.get("getNowPlaying", &[]).await.ok();
    assert_eq!(now["nowPlaying"]["entry"].as_array().unwrap().len(), 2);
    fixture
        .get(
            "scrobble",
            &[
                ("id", "tr-wy-song-0"),
                ("id", "tr-wy-song-1"),
                ("time", "1700000000123"),
                ("time", "1700000001456"),
                ("submission", "true"),
                ("session", "session-1"),
            ],
        )
        .await
        .ok();
    let data = fixture.data.lock().unwrap();
    assert_eq!(data.reports.len(), 4);
    assert_eq!(data.reports[0].event, PlaybackEvent::Started);
    assert_eq!(data.reports[2].event, PlaybackEvent::Played);
    assert_eq!(data.reports[2].played_at, Some(1_700_000_000_123));
    assert_eq!(data.reports[2].duration_ms, Some(1500));
    assert_eq!(data.reports[2].client, "Amcfy");
    assert_eq!(data.reports[2].session_key.as_deref(), Some("session-1"));
}

#[tokio::test]
async fn scrobble预先验证整个数组避免非法时间造成部分写入() {
    let fixture = Fixture::new().await;
    fixture
        .get(
            "scrobble",
            &[
                ("id", "tr-wy-song-0"),
                ("id", "tr-wy-song-1"),
                ("time", "1700000000000"),
                ("time", "bad"),
            ],
        )
        .await
        .error(10);
    fixture
        .get(
            "scrobble",
            &[
                ("id", "tr-wy-song-0"),
                ("id", "tr-wy-song-1"),
                ("time", "1700000000000"),
            ],
        )
        .await
        .error(10);
    assert!(fixture.calls("playback/report").is_empty());
}

#[tokio::test]
async fn 歌词按歌手标题查找并解析多时间标签翻译罗马音与偏移() {
    let fixture = Fixture::new().await;
    let lyric = fixture
        .get("getLyrics", &[("artist", "歌手 1"), ("title", "歌曲")])
        .await
        .ok()["lyrics"]
        .clone();
    assert!(
        lyric["value"]
            .as_str()
            .unwrap()
            .contains("[00:01.50]First line")
    );
    assert!(lyric["value"].as_str().unwrap().contains("[offset:500]"));
    assert_eq!(
        fixture.calls("catalog/lyric/find")[0].body,
        json!({"artist":"歌手 1","title":"歌曲"})
    );
    let result = fixture
        .get("getLyricsBySongId", &[("id", "tr-wy-song-0")])
        .await
        .ok();
    let lyrics = result["lyricsList"]["structuredLyrics"].as_array().unwrap();
    assert_eq!(lyrics.len(), 3);
    assert_eq!(lyrics[0]["synced"], true);
    assert_eq!(lyrics[0]["offset"], 500);
    assert_eq!(lyrics[0]["line"][0]["start"], 1500);
    assert_eq!(lyrics[0]["line"][2]["start"], 4001);
    assert_eq!(lyrics[0]["line"][0]["value"], "第一行<&>");
    assert_eq!(lyrics[1]["lang"], "zho");
    assert_eq!(lyrics[2]["lang"], "rom");
}

#[tokio::test]
async fn 歌词优先同步逐字歌词并对无同步正文回落普通行() {
    let fixture = Fixture::new().await;
    fixture.data.lock().unwrap().lyrics = Lyrics {
        lyric: "说明\n普通行".into(),
        tlyric: None,
        rlyric: None,
        lxlyric: Some("[00:01.50]<0,100>逐字行".into()),
    };
    let root = fixture
        .get("getLyricsBySongId", &[("id", "tr-wy-song-0")])
        .await
        .ok();
    assert_eq!(root["lyricsList"]["structuredLyrics"][0]["synced"], true);
    assert_eq!(
        root["lyricsList"]["structuredLyrics"][0]["line"][0]["value"],
        "逐字行"
    );
    fixture.data.lock().unwrap().lyrics.lxlyric = None;
    let root = fixture
        .get("getLyricsBySongId", &[("id", "tr-wy-song-0")])
        .await
        .ok();
    let primary = &root["lyricsList"]["structuredLyrics"][0];
    assert_eq!(primary["synced"], false);
    assert!(primary["line"][0].get("start").is_none());
    fixture.data.lock().unwrap().lyrics.lyric = "[ti:标题]\n[00:00.00]".into();
    assert_eq!(
        fixture
            .get("getLyricsBySongId", &[("id", "tr-wy-song-0")])
            .await
            .ok()["lyricsList"]["structuredLyrics"],
        json!([])
    );
}

#[tokio::test]
async fn stream与download仅返回交付票据且用途质量下载头符合契约() {
    let fixture = Fixture::new().await;
    let response = fixture.get("stream", &[("id", "tr-wy-song-0")]).await;
    assert!(response.body.is_empty());
    assert_eq!(
        response.headers[lxsc_proto::header::DELIVER],
        "audio-ticket"
    );
    let request = fixture.calls("playback/prepare")[0].body.clone();
    assert_eq!(request["purpose"], "stream");
    assert_eq!(request["record"], true);
    assert!(request.get("quality").is_none());
    let response = fixture
        .get(
            "download",
            &[
                ("id", "tr-wy-song-0"),
                ("format", "mp3"),
                ("maxBitRate", "192"),
                ("proxy", "true"),
            ],
        )
        .await;
    assert!(response.body.is_empty());
    assert_eq!(
        response.headers[lxsc_proto::header::DELIVER],
        "audio-ticket"
    );
    let disposition = response.headers[lxsc_proto::header::DELIVER_DISPOSITION]
        .to_str()
        .unwrap();
    assert!(disposition.starts_with("attachment; filename=\""));
    assert!(disposition.contains("filename*=UTF-8''"));
    assert!(disposition.contains("%E6%AD%8C%E6%9B%B2"));
    let request = fixture.calls("playback/prepare").pop().unwrap().body;
    assert_eq!(request["quality"], "192k");
    assert_eq!(request["purpose"], "download");
    assert_eq!(request["record"], false);
    assert_eq!(request["delivery"], "proxy");
}

#[tokio::test]
async fn 封面六类目标与尺寸均转交宿主且不读取图像正文() {
    let fixture = Fixture::new().await;
    let (artist, album) = references(&fixture).await;
    for (id, field) in [
        ("tr-wy-song-0", "trackId"),
        (artist.as_str(), "artist"),
        (album.as_str(), "album"),
        ("pl-seed", "playlistId"),
        ("lb-wy-hot", "boardId"),
        ("cover-fixture-cover", "coverId"),
    ] {
        let response = fixture
            .get("getCoverArt.view", &[("id", id), ("size", "9000")])
            .await;
        assert!(response.body.is_empty());
        assert_eq!(
            response.headers[lxsc_proto::header::DELIVER_COVER],
            "cover-ticket"
        );
        let call = fixture.calls("cover/prepare").pop().unwrap();
        assert!(call.body["target"].get(field).is_some(), "{field}");
        assert_eq!(call.body["size"], 4096);
    }
    for (size, expected) in [
        (None, None),
        (Some("0"), None),
        (Some("00"), None),
        (Some(""), Some(300)),
    ] {
        let mut params = vec![("id", "tr-wy-song-0")];
        if let Some(value) = size {
            params.push(("size", value));
        }
        let response = fixture.get("getCoverArt", &params).await;
        assert!(response.body.is_empty(), "size={size:?}");
        assert_eq!(
            response.headers[lxsc_proto::header::DELIVER_COVER],
            "cover-ticket"
        );
        let call = fixture.calls("cover/prepare").pop().unwrap();
        assert_eq!(call.body.get("size").map(|n| n.as_u64().unwrap()), expected);
    }
    let prepared = fixture.calls("cover/prepare").len();
    for size in ["-1", "abc", "4294967296"] {
        fixture
            .get("getCoverArt", &[("id", "tr-wy-song-0"), ("size", size)])
            .await
            .error(10);
    }
    assert_eq!(fixture.calls("cover/prepare").len(), prepared);
    fixture
        .get("getCoverArt", &[("id", "https://untrusted.invalid/image")])
        .await
        .error(70);
}

#[tokio::test]
async fn 媒体宿主错误保留兼容错误码状态重试头而不返回伪交付() {
    let fixture = Fixture::new().await;
    for (id, status, code) in [
        ("tr-wy-not-found", StatusCode::OK, 70),
        ("tr-wy-busy", StatusCode::SERVICE_UNAVAILABLE, 0),
        ("tr-wy-unavailable", StatusCode::BAD_GATEWAY, 0),
        ("tr-wy-range", StatusCode::RANGE_NOT_SATISFIABLE, 0),
    ] {
        let response = fixture.get("download", &[("id", id)]).await;
        assert_eq!(response.status, status);
        response.error(code);
        assert!(!response.headers.contains_key(lxsc_proto::header::DELIVER));
        if id != "tr-wy-not-found" {
            assert_eq!(response.headers["retry-after"], "2");
        }
    }
    let response = fixture.get("getCoverArt", &[("id", "tr-wy-busy")]).await;
    assert_eq!(response.status, StatusCode::SERVICE_UNAVAILABLE);
    response.error(0);
}

#[tokio::test]
async fn head仅开放媒体并让错误状态表达无正文失败() {
    let fixture = Fixture::new().await;
    for (endpoint, id, expected) in [
        ("stream.view", "tr-wy-song-0", StatusCode::OK),
        ("download", "tr-wy-not-found", StatusCode::NOT_FOUND),
        ("download", "tr-wy-range", StatusCode::RANGE_NOT_SATISFIABLE),
    ] {
        let response = fixture
            .request(
                Method::HEAD,
                endpoint,
                &[("u", "admin"), ("p", PASSWORD), ("f", "json"), ("id", id)],
                &[],
            )
            .await;
        assert_eq!(response.status, expected);
        assert!(response.body.is_empty());
    }
    assert!(
        fixture
            .calls("playback/prepare")
            .iter()
            .all(|call| call.body["record"] == false),
        "HEAD 不得记录播放尝试"
    );
    let response = fixture
        .request(
            Method::HEAD,
            "deletePlaylist",
            &[("u", "admin"), ("p", PASSWORD), ("id", "pl-seed")],
            &[],
        )
        .await;
    assert_eq!(response.status, StatusCode::METHOD_NOT_ALLOWED);
    assert!(fixture.calls("playlists/delete").is_empty());
}

#[tokio::test]
async fn 路由表全部端点都提供约定响应并保留_go空能力兼容() {
    for endpoint in lxsc_plugin_subsonic::ENDPOINTS {
        let fixture = Fixture::new().await;
        let song = fixture.get("getSong", &[("id", "tr-wy-song-0")]).await.ok()["song"].clone();
        let artist = song["artistId"].as_str().unwrap();
        let album = song["albumId"].as_str().unwrap();
        let id = match *endpoint {
            "getArtist" | "getArtistInfo" | "getArtistInfo2" => artist,
            "getAlbum" | "getAlbumInfo" | "getAlbumInfo2" => album,
            "getPlaylist" | "deletePlaylist" => "pl-seed",
            "getMusicDirectory" => "1",
            _ => "tr-wy-song-0",
        };
        let response = fixture
            .get(
                endpoint,
                &[
                    ("id", id),
                    ("artist", "歌手 1"),
                    ("title", "歌曲"),
                    ("query", "音乐"),
                    ("type", "newest"),
                    ("genre", "网易云"),
                    ("name", "通用歌单"),
                    ("playlistId", "pl-seed"),
                    ("rating", "3"),
                ],
            )
            .await;
        if *endpoint == "getAvatar" {
            response.error(70);
        } else if matches!(*endpoint, "stream" | "download" | "getCoverArt") {
            assert!(response.body.is_empty());
        } else {
            assert_eq!(response.ok()["type"], "lxsc", "{endpoint}");
        }
    }
}

#[tokio::test]
async fn 浏览目录歌手专辑延迟读取且信息封面链接包含宿主挂载前缀() {
    let fixture = Fixture::new().await;
    let (artist, album) = references(&fixture).await;
    let before = fixture.calls("catalog/album").len();
    let root = fixture
        .get("getMusicDirectory", &[("id", &artist)])
        .await
        .ok();
    let page = root["directory"]["child"][0]["id"].as_str().unwrap();
    fixture.get("getMusicDirectory", &[("id", page)]).await.ok();
    assert_eq!(fixture.calls("catalog/album").len(), before);
    let directory = fixture
        .get("getMusicDirectory", &[("id", &album)])
        .await
        .ok();
    assert_eq!(directory["directory"]["child"].as_array().unwrap().len(), 2);
    for endpoint in ["getArtistInfo", "getArtistInfo2"] {
        let root = fixture.get(endpoint, &[("id", &artist)]).await.ok();
        let info = &root[if endpoint.ends_with('2') {
            "artistInfo2"
        } else {
            "artistInfo"
        }];
        assert!(
            info["smallImageUrl"]
                .as_str()
                .unwrap()
                .starts_with("https://music.invalid/subsonic/rest/getCoverArt.view?")
        );
    }
}

#[tokio::test]
async fn 专辑列表类型排序资料库范围与分页均可用() {
    let fixture = Fixture::new().await;
    for kind in [
        "recent",
        "frequent",
        "newest",
        "starred",
        "random",
        "alphabeticalByName",
        "alphabeticalByArtist",
        "highest",
        "byGenre",
        "byYear",
    ] {
        let root = fixture
            .get(
                "getAlbumList2",
                &[
                    ("type", kind),
                    ("size", "1"),
                    ("offset", "1"),
                    ("genre", "网易云"),
                    ("fromYear", "2000"),
                    ("toYear", "2030"),
                ],
            )
            .await
            .ok();
        assert!(root["albumList2"]["album"].as_array().unwrap().len() <= 1);
    }
    assert!(fixture.calls("catalog/board").is_empty());
    fixture
        .get("getAlbumList", &[("type", "invalid")])
        .await
        .error(10);
}

#[tokio::test]
async fn 全部宿主能力经真实_sdk与_mock完成类型化协议往返() -> anyhow::Result<()> {
    let fixture = Fixture::new().await;
    let host = fixture.host.for_request("req-capability-contract");
    macro_rules! call {
        ($name:ident, GET, $endpoint:ident, $request:ty, $response:ty) => {{
            let _: $response = host.$name().await?;
        }};
        ($name:ident, POST, $endpoint:ident, $request:ty, $response:ty) => {{
            let request: $request = serde_json::from_value(sample(stringify!($name)))?;
            let _: $response = host.$name(&request).await?;
        }};
    }
    macro_rules! all {
        ($(($name:ident, $method:ident, $endpoint:ident, $request:ty, $response:ty)),+ $(,)?) => { $(call!($name, $method, $endpoint, $request, $response);)+ };
    }
    lxsc_proto::for_each_host_endpoint!(all);
    host.auth_verify(&AuthVerifyRequest::Sha256 {
        username: "admin".into(),
        digest: hex::encode(sha2::Sha256::digest(PASSWORD.as_bytes())),
    })
    .await?;
    assert!(
        fixture
            .data
            .lock()
            .unwrap()
            .calls
            .iter()
            .all(|call| call.request_id == "req-capability-contract")
    );
    Ok(())
}

fn sample(method: &str) -> Value {
    let id = "tr-wy-song-0";
    let artist = artist(0);
    let album = album(0);
    match method {
        "auth_verify" => json!({"method":"password","username":"admin","password":PASSWORD}),
        "users_get" | "library_tracks" | "playlists_list" | "ratings_list" | "queue_get" => {
            json!({"userId":1})
        }
        "users_list" | "playback_now_playing" => json!({}),
        "catalog_track" => json!({"id":id,"localOnly":true}),
        "catalog_tracks" => json!({"ids":[id]}),
        "catalog_search_tracks" | "catalog_search_artists" | "catalog_search_albums" => {
            json!({"query":"音乐","page":1,"limit":2})
        }
        "catalog_artist" => json!({"artist":artist}),
        "catalog_artist_albums" => json!({"artist":artist,"page":1}),
        "catalog_artist_tracks" => json!({"artist":artist,"limit":2}),
        "catalog_album" => json!({"album":album}),
        "catalog_boards" => json!({}),
        "catalog_board" => json!({"id":"lb-wy-hot"}),
        "catalog_songlists" => json!({"platform":"wy","page":1}),
        "catalog_songlist_tags" => json!({"platform":"wy"}),
        "catalog_songlist" => json!({"platform":"wy","id":"remote","page":1}),
        "catalog_lyric" => json!({"trackId":id}),
        "catalog_lyric_find" => json!({"artist":"歌手","title":"歌曲"}),
        "library_contains" => json!({"userId":1,"trackIds":[id]}),
        "library_search" => json!({"query":"歌曲","limit":2,"offset":0}),
        "playlists_get" | "playlists_delete" => json!({"userId":1,"id":"pl-seed"}),
        "playlists_create" => json!({"userId":1,"name":"协议歌单","trackIds":[id]}),
        "playlists_update" => json!({"userId":1,"id":"pl-seed","name":"改名"}),
        "playlists_tracks_replace" => json!({"userId":1,"id":"pl-seed","trackIds":[id]}),
        "playlists_tracks_add" => {
            json!({"userId":1,"id":"pl-seed","trackIds":["tr-wy-song-1"],"at":"end"})
        }
        "playlists_tracks_remove" => json!({"userId":1,"id":"pl-seed","trackIds":[id]}),
        "playlists_cover_put" => json!({"userId":1,"contentType":"image/png","dataB64":"aGVsbG8="}),
        "stars_set" => json!({"userId":1,"starred":true,"items":[{"kind":"track","trackId":id}]}),
        "stars_list" => json!({"userId":1}),
        "ratings_set" => json!({"userId":1,"trackId":id,"rating":3}),
        "queue_put" => {
            json!({"userId":1,"queue":{"trackIds":[id],"currentId":id,"positionMs":0,"changedAt":1700000000000i64,"changedBy":"协议测试"}})
        }
        "playback_report" => json!({"userId":1,"trackId":id,"event":"played","client":"测试"}),
        "history_recent" | "history_frequent" => json!({"userId":1,"limit":2}),
        "playback_prepare" => {
            json!({"userId":1,"trackId":id,"delivery":"auto","purpose":"stream","record":true,"client":{"name":"测试"}})
        }
        "cover_prepare" => json!({"userId":1,"target":{"trackId":id},"size":300}),
        "storage_get" | "storage_delete" => json!({"keys":["contract-key"]}),
        "storage_put" => json!({"items":[{"key":"contract-key","value":{"test":true}}]}),
        "storage_list" => json!({"prefix":"contract","limit":2}),
        _ => panic!("没有为宿主能力 {method} 定义契约样本"),
    }
}

#[tokio::test]
async fn 未知方法非法路径和非媒体写入方法不会到达宿主业务() {
    let fixture = Fixture::new().await;
    fixture.get("notImplemented", &[]).await.error(0);
    let response = fixture.request(Method::PUT, "star", &[], &[]).await;
    assert_eq!(response.status, StatusCode::METHOD_NOT_ALLOWED);
    fixture.get("bad/path", &[]).await.error(0);
    fixture.get("ping.view.view", &[]).await.error(0);
    assert!(fixture.calls("stars/set").is_empty());
}

#[tokio::test]
async fn 专辑年份范围双向排序分页与未知年份均按持久资料处理() {
    let mut fixture = Fixture::new().await;
    {
        let mut data = fixture.data.lock().unwrap();
        for album in &mut data.albums {
            album.publish_time = None;
        }
        for (index, year) in [(0, 2012), (1, 2019), (2, 2015)] {
            data.albums[index].publish_time = Some(
                chrono::DateTime::parse_from_rfc3339(&format!("{year}-01-01T00:00:00Z"))
                    .unwrap()
                    .timestamp_millis(),
            );
        }
    }
    fixture
        .get(
            "search3",
            &[
                ("query", "音乐"),
                ("albumCount", "8"),
                ("songCount", "0"),
                ("artistCount", "0"),
            ],
        )
        .await
        .ok();
    fixture.app = lxsc_plugin_subsonic::router(fixture.host.clone());
    for (from, to, expected) in [
        ("2012", "2019", vec![2012, 2015, 2019]),
        ("2019", "2012", vec![2019, 2015, 2012]),
        ("2012", "2012", vec![2012]),
        ("2030", "2040", vec![]),
    ] {
        let root = fixture
            .get(
                "getAlbumList2",
                &[("type", "byYear"), ("fromYear", from), ("toYear", to)],
            )
            .await
            .ok();
        assert_eq!(
            root["albumList2"]["album"]
                .as_array()
                .unwrap()
                .iter()
                .map(|album| album["year"].as_i64().unwrap())
                .collect::<Vec<_>>(),
            expected
        );
    }
    let page = fixture
        .get(
            "getAlbumList",
            &[
                ("type", "byYear"),
                ("fromYear", "2019"),
                ("toYear", "2012"),
                ("offset", "1"),
                ("size", "1"),
            ],
        )
        .await
        .ok();
    assert_eq!(page["albumList"]["album"][0]["year"], 2015);
    let newest = fixture
        .get("getAlbumList2", &[("type", "newest"), ("size", "3")])
        .await
        .ok();
    assert_eq!(
        newest["albumList2"]["album"]
            .as_array()
            .unwrap()
            .iter()
            .map(|album| album["year"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        [2019, 2015, 2012]
    );
    fixture
        .get("getAlbumList2", &[("type", "byYear")])
        .await
        .error(10);
    for from in ["invalid", "0", "10000"] {
        fixture
            .get(
                "getAlbumList2",
                &[("type", "byYear"), ("fromYear", from), ("toYear", "2019")],
            )
            .await
            .error(10);
    }
    assert!(
        fixture.calls("catalog/album").is_empty() && fixture.calls("catalog/board").is_empty(),
        "列表不应为了补年份扫描在线专辑或榜单"
    );
}

#[tokio::test]
async fn 空搜索恢复已知专辑年份但损坏引用不能污染摘要或修复后的映射() {
    let fixture = Fixture::new().await;
    fixture.data.lock().unwrap().albums[0].track_count = Some(20);
    let known = fixture
        .get(
            "search3",
            &[
                ("query", "音乐"),
                ("albumCount", "1"),
                ("songCount", "0"),
                ("artistCount", "0"),
            ],
        )
        .await
        .ok();
    let id = known["searchResult3"]["album"][0]["id"].as_str().unwrap();
    let local = fixture
        .get(
            "search3",
            &[
                ("query", ""),
                ("albumCount", "1"),
                ("songCount", "0"),
                ("artistCount", "0"),
            ],
        )
        .await
        .ok();
    assert_eq!(
        local["searchResult3"]["album"][0]["year"],
        known["searchResult3"]["album"][0]["year"]
    );
    assert_eq!(
        local["searchResult3"]["album"][0]["songCount"], 2,
        "资料库聚合数量不应被在线专辑总曲目数覆盖"
    );
    let key = format!("refs/v1/{id}");
    fixture.data.lock().unwrap().storage.get_mut(&key).unwrap()["album"]["id"] =
        json!("another-album");
    let repaired = fixture
        .get(
            "search2",
            &[
                ("query", ""),
                ("albumCount", "1"),
                ("songCount", "0"),
                ("artistCount", "0"),
            ],
        )
        .await
        .ok();
    assert!(repaired["searchResult2"]["album"][0].get("year").is_none());
    let data = fixture.data.lock().unwrap();
    assert_eq!(data.storage[&key]["album"]["id"], "album-0");
    assert!(
        data.storage[&key]["album"]
            .get("publishTime")
            .is_none_or(Value::is_null),
        "修复引用时不能继承另一实体的发行时间"
    );
}

#[tokio::test]
async fn 本地全角前缀含半角冒号时不得误调用在线搜索() {
    let fixture = Fixture::new().await;
    fixture
        .get(
            "search3",
            &[
                ("query", "local：专辑:歌曲"),
                ("songCount", "1"),
                ("albumCount", "0"),
                ("artistCount", "0"),
            ],
        )
        .await
        .ok();
    assert!(fixture.calls("catalog/search/tracks").is_empty());
    assert_eq!(
        fixture.calls("library/search")[0].body["query"],
        "专辑:歌曲"
    );
    fixture
        .get(
            "search3",
            &[
                ("query", "wy：标题:副标题"),
                ("songCount", "1"),
                ("albumCount", "0"),
                ("artistCount", "0"),
            ],
        )
        .await
        .ok();
    let calls = fixture.calls("catalog/search/tracks");
    assert_eq!(calls[0].body["query"], "标题:副标题");
    assert_eq!(calls[0].body["platforms"], json!(["wy"]));
}

#[tokio::test]
async fn 私有存储失败不能签发无法跨重启反解的资源_id() {
    let fixture = Fixture::new().await;
    fixture
        .data
        .lock()
        .unwrap()
        .failures
        .insert("storage/put".into(), ErrorCode::Internal);
    let response = fixture.get("search3", &[("query", "音乐")]).await;
    response.error(0);
    assert!(response.root().get("searchResult3").is_none());
    assert!(fixture.data.lock().unwrap().storage.is_empty());
}

#[tokio::test]
async fn api密钥认证后的引用持久化不包含任何客户端凭据() {
    let fixture = Fixture::new().await;
    fixture
        .request(
            Method::GET,
            "search3",
            &[("apiKey", API_KEY), ("f", "json"), ("query", "音乐")],
            &[],
        )
        .await
        .ok();
    let data = fixture.data.lock().unwrap();
    assert!(!data.storage.is_empty());
    assert!(
        data.storage
            .keys()
            .all(|key| key.starts_with("refs/v1/") || key.starts_with("search/v1/"))
    );
    let encoded = serde_json::to_string(&data.storage).unwrap();
    assert!(!encoded.contains(API_KEY) && !encoded.contains(PASSWORD));
}

#[tokio::test]
async fn 分类歌手目录的子项父级指向实际分类而不是祖父目录() {
    let fixture = Fixture::new().await;
    let (artist, _) = references(&fixture).await;
    fixture.get("star", &[("artistId", &artist)]).await.ok();
    for category in ["ad-seen", "ad-search", "ad-starred"] {
        let directory = fixture
            .get("getMusicDirectory", &[("id", category)])
            .await
            .ok();
        let children = directory["directory"]["child"].as_array().unwrap();
        assert!(!children.is_empty());
        assert!(children.iter().all(|child| child["parent"] == category));
    }
}

#[tokio::test]
async fn 非法表单按查询指定格式返回错误且不回显原始正文() {
    use axum::{
        body::{Body, to_bytes},
        extract::Request,
    };
    use lxsc_plugin_sdk::ServiceContext;
    use tower::ServiceExt as _;

    let fixture = Fixture::new().await;
    for (query, content_type) in [
        ("", "application/xml; charset=utf-8"),
        ("f=json", "application/json; charset=utf-8"),
        (
            "f=jsonp&callback=app.done",
            "application/javascript; charset=utf-8",
        ),
    ] {
        let mut request = Request::builder()
            .method(Method::POST)
            .uri(format!("/rest/ping?{query}"))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(vec![0xff]))
            .unwrap();
        request.extensions_mut().insert(ServiceContext {
            mount: "/subsonic".into(),
            origin: "https://music.invalid".into(),
            client_ip: "127.0.0.1".parse().unwrap(),
            secure: true,
            request_id: "invalid-form".into(),
        });
        let response = fixture.app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.headers()["content-type"], content_type);
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        if query.is_empty() {
            let xml = roxmltree::Document::parse(text).unwrap();
            assert_eq!(xml.root_element().attribute("status"), Some("failed"));
            assert_eq!(
                xml.descendants()
                    .find(|node| node.tag_name().name() == "error")
                    .unwrap()
                    .attribute("code"),
                Some("10")
            );
        } else {
            let text = text
                .strip_prefix("app.done(")
                .and_then(|text| text.strip_suffix(");"))
                .unwrap_or(text);
            let value: Value = serde_json::from_str(text).unwrap();
            assert_eq!(value["subsonic-response"]["error"]["code"], 10);
        }
    }
    assert!(fixture.calls("auth/verify").is_empty());
}

#[test]
fn mock曲目本身符合公共类型且不附带平台私有数据() {
    for index in 0..16 {
        let track = track(index);
        track.validate().unwrap();
        assert!(track.extra.is_none());
    }
}
