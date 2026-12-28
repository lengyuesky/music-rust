//! 原生目录能力的离线 HTTP 样本，执行真实平台解析器而不是替代 SDK 返回值。
use super::*;

fn singer_search_reply(platform: &str) -> Reply {
    match platform {
        "wy" => Reply::json(
            "/eapi/batch",
            json!({"code":200,"result":{"artists":[{"id":42,"name":"测试歌手","albumSize":7}],"artistCount":7}}),
        ),
        "tx" => Reply::json(
            "musicu.fcg",
            json!({"code":0,"req":{"code":0,"data":{"body":{"singer":{"list":[{"singerMID":"42","singerName":"测试歌手","albumNum":7}],"total":7}}}}}),
        ),
        _ => unreachable!(),
    }
}
fn album_search_reply(platform: &str) -> Reply {
    match platform {
        "wy" => Reply::json(
            "/eapi/batch",
            json!({"code":200,"result":{"albums":[{"id":77,"name":"测试专辑","artist":{"id":42,"name":"测试歌手"},"size":3,"publishTime":1577923200000_i64}],"albumCount":7}}),
        ),
        "tx" => Reply::json(
            "musicu.fcg",
            json!({"code":0,"req":{"code":0,"data":{"body":{"album":{"list":[{"albumMID":"77","albumName":"测试专辑","singerName":"测试歌手","singer":[{"mid":"42","name":"测试歌手"}],"song_count":3,"pubTime":"2020-01-02"}],"total":7}}}}}),
        ),
        _ => unreachable!(),
    }
}
macro_rules! metadata_search {
    ($($name:ident => $platform:literal),+ $(,)?) => { $(
        #[tokio::test] async fn $name() {
            let http = Http::new().await; let env = environment(&http).await;
            http.push(singer_search_reply($platform));
            let artists = operation(&env,$platform).search_artists(search()).await.unwrap();
            assert_eq!(artists.items[0].id.as_deref(),Some("42")); assert_eq!(artists.items[0].album_count,Some(7)); assert!(artists.has_more);
            http.push(album_search_reply($platform));
            let albums = operation(&env,$platform).search_albums(search()).await.unwrap();
            assert_eq!(albums.items[0].id.as_deref(),Some("77")); assert_eq!(albums.items[0].publish_time,Some(1577923200000));
            assert_eq!(albums.items[0].artist_id.as_deref(),Some("42")); assert!(albums.has_more); assert_eq!(http.count(),2); http.drained();
        }
    )+ };
}
metadata_search!(网易云原生歌手专辑搜索 => "wy", qq原生歌手专辑搜索 => "tx");

fn seed_artist(http: &Http, platform: &str) {
    match platform {
        "wy" => http.push(Reply::json("/artist/head/info/get",json!({"code":200,"data":{"artist":{"id":42,"name":"测试歌手","briefDesc":"测试简介","musicSize":10,"albumSize":7,"avatar":"https://image.example.test/42"}}}))),
        "tx" => {
            http.push(Reply::json("musicu.fcg",json!({"code":0,"singer":{"code":0,"data":{"singer_info":{"mid":"42","name":"测试歌手"},"total_song":10,"total_album":7}}})));
            http.push(Reply::text("fcg_get_singer_desc", "<desc><![CDATA[测试简介]]></desc>"));
        }
        "kg" => http.push(Reply::json("/singer/info",json!({"error_code":0,"data":{"singerid":42,"singername":"测试歌手","intro":"测试简介","imgurl":"https://image.example.test/{size}","grade":1,"songcount":10,"albumcount":7}}))),
        _ => unreachable!(),
    }
}
macro_rules! artists {
    ($($name:ident => $platform:literal),+ $(,)?) => { $(
        #[tokio::test] async fn $name() {
            let http = Http::new().await; seed_artist(&http,$platform); let env = environment(&http).await;
            let result = operation(&env,$platform).artist(ArtistRequest {artist:artist_ref($platform)}).await.unwrap();
            assert_eq!(result.artist.id.as_deref(),Some("42")); assert_eq!(result.artist.name,"测试歌手");
            assert_eq!(result.artist.album_count,Some(7)); assert_eq!(result.track_count,Some(10)); assert_eq!(result.description.as_deref(),Some("测试简介")); http.drained();
        }
    )+ };
}
artists!(网易云真实歌手详情 => "wy", qq真实歌手详情 => "tx", 酷狗真实歌手详情 => "kg");

fn artist_albums_reply(platform: &str) -> Reply {
    match platform {
        "wy" => Reply::json(
            "/artist/albums/42",
            json!({"code":200,"artist":{"albumSize":7},"hotAlbums":[{"id":77,"name":"测试专辑","picUrl":"https://image.example.test/77","artists":[{"id":42,"name":"测试歌手"}],"publishTime":1577923200000_i64,"size":3}]}),
        ),
        "tx" => Reply::json(
            "musicu.fcg",
            json!({"code":0,"singerAlbum":{"code":0,"data":{"total":7,"list":[{"album_id":9,"album_mid":"77","album_name":"测试专辑","singer_name":"测试歌手","pub_time":"2020-01-02","total_num":3}]}}}),
        ),
        "kg" => Reply::json(
            "/singer/album",
            json!({"error_code":0,"data":{"total":7,"info":[{"albumid":77,"albumname":"测试专辑","singername":"测试歌手","songcount":3,"sizable_cover":"https://image.example.test/{size}"}]}}),
        ),
        _ => unreachable!(),
    }
}
macro_rules! artist_albums {
    ($($name:ident => $platform:literal),+ $(,)?) => { $(
        #[tokio::test] async fn $name() {
            let http = Http::new().await; http.push(artist_albums_reply($platform)); let env = environment(&http).await;
            let result = operation(&env,$platform).artist_albums(ArtistAlbumsRequest {artist:artist_ref($platform),page:2,limit:2}).await.unwrap();
            assert_eq!(result.items[0].id.as_deref(),Some("77")); assert_eq!(result.items[0].track_count,Some(3)); assert_eq!(result.items[0].artist_id.as_deref(),Some("42")); assert!(result.has_more);
            assert_eq!(http.count(),1); http.drained();
        }
    )+ };
}
artist_albums!(网易云真实歌手专辑 => "wy", qq真实歌手专辑 => "tx", 酷狗真实歌手专辑 => "kg");

fn seed_mg_album_page(http: &Http, page: u32, keys: &[&str], total: u64) {
    http.push(Reply::json(&format!("queryAlbumSong?albumId=77&pageNo={page}"),json!({"code":"000000","songList":keys.iter().map(|key| mg_info_song(key)).collect::<Vec<_>>()})));
    http.push(Reply::json("resource/album/v2.0",json!({"code":"000000","title":"测试专辑","imgItems":[{"img":"https://image.example.test/77"}],"summary":"测试简介","singer":"测试歌手","opNumItem":{"playNum":10},"totalCount":total})));
}
fn seed_album(http: &Http, platform: &str) {
    match platform {
        "wy" => http.push(Reply::json("/v1/album/77",json!({"code":200,"songs":[wy_song(123)],"album":{"name":"测试专辑","publishTime":1577923200000_i64}}))),
        "tx" => http.push(Reply::json("fcg_v8_album_info_cp",json!({"code":0,"data":{"name":"测试专辑","aDate":"2020-01-02","list":[{"songid":123,"songmid":"123","songname":"测试曲目","singer":[{"mid":"42","name":"测试歌手"}],"albumid":77,"albummid":"77","albumname":"测试专辑","interval":201,"strMediaMid":"MEDIA123","size128":1000,"size320":2000,"sizeflac":3000,"sizehires":4000}]}}))),
        "kw" => {
            let raw = json!({"name":"测试专辑","albumid":"77","songnum":"1","img":"https://image.example.test/77","artist":"测试歌手","info":"测试简介","musiclist":[{"id":"123","name":"测试曲目","artist":"测试歌手","pic":"https://image.example.test/77","formats":"MP3128|MP3H|ALFLAC|HIRFLAC"}]});
            // 酷我此接口使用单引号对象文本，不能误用通用 JSON 对象绕过真实解析器。
            http.push(Reply::text("stype=albuminfo",raw.to_string().replace('"',"'")));
        }
        "kg" => {
            http.push(Reply::json("/album/song",json!({"error_code":0,"data":{"info":[{"hash":"abcdef0123"}],"total":1}})));
            http.push(track_reply("kg"));
            http.push(Reply::json("container/v1/album",json!({"error_code":0,"data":[{"album_name":"测试专辑","sizable_cover":"https://image.example.test/{size}","intro":"测试简介","author_name":"测试歌手"}]})));
        }
        "mg" => seed_mg_album_page(http,1,&["123"],1),
        _ => unreachable!(),
    }
}
macro_rules! albums {
    ($($name:ident => $platform:literal),+ $(,)?) => { $(
        #[tokio::test] async fn $name() {
            let http = Http::new().await; seed_album(&http,$platform); let env = environment(&http).await;
            let result = operation(&env,$platform).album(AlbumRequest {album:album_ref($platform)}).await.unwrap();
            assert_eq!(result.album.name,"测试专辑"); assert_eq!(result.album.artist,"测试歌手"); assert_eq!(result.album.track_count,Some(1)); assert_eq!(result.items.len(),1);
            result.items[0].validate_platform_result().unwrap(); assert_eq!(result.items[0].name,"测试曲目");
            if matches!($platform,"wy"|"tx") { assert_eq!(result.album.publish_time,Some(1577923200000)); }
            http.drained();
        }
    )+ };
}
albums!(网易云真实专辑 => "wy", qq真实专辑 => "tx", 酷我真实专辑 => "kw", 酷狗真实专辑 => "kg", 咪咕真实专辑 => "mg");
#[tokio::test]
async fn 咪咕专辑完整读取五十加二十五尾页() {
    let http = Http::new().await;
    let first = (1..=50).map(|key| key.to_string()).collect::<Vec<_>>();
    let last = (51..=75).map(|key| key.to_string()).collect::<Vec<_>>();
    seed_mg_album_page(
        &http,
        1,
        &first.iter().map(String::as_str).collect::<Vec<_>>(),
        75,
    );
    seed_mg_album_page(
        &http,
        2,
        &last.iter().map(String::as_str).collect::<Vec<_>>(),
        75,
    );
    let env = environment(&http).await;
    let result = operation(&env, "mg")
        .album(AlbumRequest {
            album: album_ref("mg"),
        })
        .await
        .unwrap();
    assert_eq!(result.items.len(), 75);
    assert_eq!(result.items[74].key, "75");
    assert_eq!(http.count(), 4);
    http.drained();
}
#[tokio::test]
async fn 专辑分页总数变化与重复页不返回部分成功() {
    for changed in [false, true] {
        let http = Http::new().await;
        seed_mg_album_page(&http, 1, &["1", "2"], 3);
        seed_mg_album_page(
            &http,
            2,
            if changed { &["3"] } else { &["1", "2"] },
            if changed { 4 } else { 3 },
        );
        let env = environment(&http).await;
        assert_eq!(
            operation(&env, "mg")
                .album(AlbumRequest {
                    album: album_ref("mg")
                })
                .await
                .unwrap_err()
                .code,
            ErrorCode::Upstream
        );
        http.drained();
    }
}
#[tokio::test]
async fn 专辑尾页无效键只过滤曲目不误判提前结束() {
    let http = Http::new().await;
    seed_mg_album_page(&http, 1, &["1", "2"], 3);
    seed_mg_album_page(&http, 2, &["bad/key"], 3);
    let env = environment(&http).await;
    let result = operation(&env, "mg")
        .album(AlbumRequest {
            album: album_ref("mg"),
        })
        .await
        .unwrap();
    assert_eq!(result.items.len(), 2);
    http.drained();
}

async fn kw_board_reply(env: &Environment) -> Reply {
    env.evaluate("kw-encode.js",r#"
        globalThis.encodeKwBoard = value => {
            const cipher = require('crypto').createCipheriv('aes-128-ecb',Buffer.from([112,87,39,61,199,250,41,191,57,68,45,114,221,94,140,228]),'');
            return Buffer.concat([cipher.update(Buffer.from(JSON.stringify(value))),cipher.final()]).toString('base64');
        };
    "#,CallOptions::default()).await.unwrap();
    let raw = json!({"code":200,"data":{"total":201,"musiclist":[{"id":123,"name":"测试曲目","artist":"测试歌手","artistid":"42","album":"测试专辑","albumId":77,"duration":"201","pic":"https://image.example.test/77","n_minfo":kw_search_song()["N_MINFO"]}]}});
    let encoded = env
        .call("encodeKwBoard", vec![raw], CallOptions::default())
        .await
        .unwrap();
    Reply::text("/bang/bang_info", encoded.as_str().unwrap().to_owned())
}
async fn seed_board(http: &Http, env: &Environment, platform: &str) {
    match platform {
        "wy" => { http.push(Reply::json("/playlist/detail",json!({"code":200,"playlist":{"trackIds":[{"id":123}]}}))); http.push(track_reply("wy")); }
        "tx" => {
            http.push(Reply::text("wk_v15/top.html",r#"<i class="play_cover__btn c_tx_link js_icon_play" data-listkey="key" data-listname="榜单" data-tid="top/26" data-date="2026_01" title="播放"></i>"#));
            http.push(Reply::json("musicu.fcg",json!({"code":0,"toplist":{"code":0,"data":{"data":{"totalNum":701},"songInfoList":[tx_song()]}}})));
        }
        "kw" => http.push(kw_board_reply(env).await),
        "kg" => http.push(Reply::json("/rank/song",json!({"errcode":0,"data":{"total":201,"info":[{"audio_id":123,"hash":"abcdef0123","songname":"测试曲目","authors":[{"author_name":"测试歌手","author_id":42}],"remark":"测试专辑","album_id":77,"duration":201,"filesize":1000,"320filesize":2000,"320hash":"HQ","sqfilesize":3000,"sqhash":"SQ","filesize_high":4000,"hash_high":"HR"}]}}))),
        "mg" => http.push(Reply::json("querycontentbyId",json!({"code":"000000","columnInfo":{"contents":[{"objectInfo":mg_info_song("123")}]}}))),
        _ => unreachable!(),
    }
}
macro_rules! boards {
    ($($name:ident => $platform:literal),+ $(,)?) => { $(
        #[tokio::test] async fn $name() {
            let http = Http::new().await; let env = environment(&http).await; seed_board(&http,&env,$platform).await;
            let result = operation(&env,$platform).board_tracks(IdPageRequest {id:"26".into(),page:2}).await.unwrap();
            if matches!($platform,"wy"|"mg") { assert_eq!(result.page_size,0); assert!(result.page.items.is_empty()); assert!(!result.page.has_more); }
            else { assert_eq!(result.page_size,if $platform == "tx" {300} else {100}); assert_eq!(result.page.items.len(),1); assert!(result.page.has_more); result.page.items[0].validate_platform_result().unwrap(); }
            if $platform == "tx" {
                let observed = http.state.observed.lock().unwrap();
                let body: Value = serde_json::from_slice(&observed.iter().find(|(url,_)| url.contains("musicu.fcg")).unwrap().1).unwrap();
                assert_eq!(body["toplist"]["param"]["offset"],300);
            }
            http.drained();
        }
    )+ };
}
boards!(网易云真实整榜页码 => "wy", qq真实榜单分页 => "tx", 酷我真实加密榜单分页 => "kw", 酷狗真实榜单分页 => "kg", 咪咕真实整榜页码 => "mg");

fn seed_songlists(http: &Http, platform: &str) {
    match platform {
        "wy" => http.push(Reply::json("/playlist/list",json!({"code":200,"total":7,"playlists":[{"id":9,"name":"测试歌单","creator":{"nickname":"作者"},"playCount":100,"coverImgUrl":"https://image.example.test/9","description":"简介","trackCount":3}]}))),
        "tx" => http.push(Reply::json("musicu.fcg",json!({"code":0,"playlist":{"code":0,"data":{"total":7,"v_playlist":[{"tid":9,"title":"测试歌单","creator_info":{"nick":"作者"},"access_num":100,"cover_url_medium":"https://image.example.test/9","desc":"简介","song_ids":[1,2,3]}]}}}))),
        "kw" => http.push(Reply::json("getRcmPlayList",json!({"code":200,"data":{"total":7,"pn":1,"rn":36,"data":[{"id":9,"digest":8,"name":"测试歌单","uname":"作者","listencnt":100,"img":"https://image.example.test/9","desc":"简介","total":3,"favorcnt":10}]}}))),
        "kg" => {
            http.push(Reply::json("is_ajax=1",json!({"status":1,"special_db":[{"specialid":9,"specialname":"测试歌单","nickname":"作者","total_play_count":100,"img":"https://image.example.test/9","intro":"简介","songcount":3,"publish_time":1577923200000_i64}]})));
            http.push(Reply::json("is_smarty=1",json!({"status":1,"data":{"params":{"pagesize":30,"p":1,"total":7}}})));
            http.push(Reply::json("guess_special_recommend",json!({"status":1,"data":{"special_list":[]}})));
        }
        "mg" => http.push(Reply::json("playlist-square-recommend",json!({"code":"000000","data":{"contents":[{"resType":"2021","resId":"9","txt":"测试歌单","txt2":"简介","img":"https://image.example.test/9"}]}}))),
        _ => unreachable!(),
    }
}
macro_rules! songlists {
    ($($name:ident => $platform:literal),+ $(,)?) => { $(
        #[tokio::test] async fn $name() {
            let http = Http::new().await; seed_songlists(&http,$platform); let env = environment(&http).await;
            let page = operation(&env,$platform).songlists(SonglistsRequest {sort_id:None,tag_id:None,page:1}).await.unwrap();
            assert_eq!(page.items.len(),1); assert_eq!(page.items[0].name,"测试歌单"); assert_eq!(page.total,if $platform == "mg" {None} else {Some(7)});
            if $platform == "kw" { assert!(http.state.observed.lock().unwrap()[0].0.contains("order=new")); }
            if $platform == "kg" { assert!(http.state.observed.lock().unwrap().iter().any(|(url,_)| url.contains("t=5"))); }
            http.drained();
        }
    )+ };
}
songlists!(网易云真实歌单列表 => "wy", qq真实歌单列表 => "tx", 酷我真实歌单列表默认排序 => "kw", 酷狗真实歌单列表默认推荐 => "kg", 咪咕真实歌单列表未知总数 => "mg");

fn seed_songlist(http: &Http, platform: &str) -> &'static str {
    match platform {
        "wy" => http.push(Reply::json("/weapi/v3/playlist/detail",json!({"code":200,"playlist":{"trackIds":[{"id":123}],"tracks":[wy_song(123)],"playCount":100,"name":"测试歌单","coverImgUrl":"https://image.example.test/9","description":"简介","creator":{"nickname":"作者"}},"privileges":[{"id":123,"maxbr":999000}]}))),
        "tx" => http.push(Reply::json("fcg_ucc_getcdinfo",json!({"code":0,"cdlist":[{"songlist":[tx_song()],"dissname":"测试歌单","logo":"https://image.example.test/9","desc":"简介","nickname":"作者","visitnum":100}]}))),
        "kw" => http.push(Reply::json("nplserver.kuwo.cn",json!({"result":"ok","rn":1000,"total":1,"title":"测试歌单","pic":"https://image.example.test/9","info":"简介","uname":"作者","playnum":100,"musiclist":[{"id":123,"name":"测试曲目","artist":"测试歌手","album":"测试专辑","albumid":77,"duration":"201","N_MINFO":kw_search_song()["N_MINFO"]}]}))),
        "kg" => {
            http.push(Reply::text("/special/single/9", "global = {\n name: \"测试歌单\",\n pic: \"https://image.example.test/9\"\n};\nglobal.data = [{\"hash\":\"abcdef0123\"}];\n<div class=\"pc_specail_text pc_singer_tab_content\" id=\"specailIntroduceWrap\">简介</div>"));
            http.push(track_reply("kg"));
        }
        "mg" => {
            let mut song = mg_search_song(); song["songName"] = json!("测试曲目"); song["audioFormats"] = mg_info_song("123")["newRateFormats"].clone();
            http.push(Reply::json("resource/playlist/song",json!({"code":"000000","data":{"songList":[song],"totalCount":1}})));
            http.push(Reply::json("resource/playlist/v2.0",json!({"code":"000000","data":{"title":"测试歌单","imgItem":{"img":"https://image.example.test/9"},"summary":"简介","ownerName":"作者","opNumItem":{"playNum":100}}})));
        }
        _ => unreachable!(),
    }
    if platform == "kg" { "id_9" } else { "9" }
}
macro_rules! songlist {
    ($($name:ident => $platform:literal),+ $(,)?) => { $(
        #[tokio::test] async fn $name() {
            let http = Http::new().await; let id = seed_songlist(&http,$platform); let env = environment(&http).await;
            let result = operation(&env,$platform).songlist(IdPageRequest {id:id.into(),page:1}).await.unwrap();
            assert_eq!(result.info.name,"测试歌单"); assert_eq!(result.info.description.as_deref(),Some("简介")); assert_eq!(result.page.items.len(),1); assert!(!result.page.has_more);
            assert_eq!(result.page_size,match $platform { "tx"|"kg"=>0,"mg"=>50,_=>1000 });
            result.page.items[0].validate_platform_result().unwrap(); http.drained();
        }
    )+ };
}
songlist!(网易云真实歌单详情 => "wy", qq真实歌单整包详情 => "tx", 酷我真实歌单详情 => "kw", 酷狗真实歌单整包详情 => "kg", 咪咕真实歌单详情 => "mg");
#[tokio::test]
async fn qq整包歌单第二页不把页码当重试次数() {
    let http = Http::new().await;
    seed_songlist(&http, "tx");
    let env = environment(&http).await;
    let result = operation(&env, "tx")
        .songlist(IdPageRequest {
            id: "9".into(),
            page: 8,
        })
        .await
        .unwrap();
    assert_eq!(result.info.name, "测试歌单");
    assert_eq!(result.page_size, 0);
    assert!(result.page.items.is_empty());
    assert_eq!(http.count(), 1);
    http.drained();
}
#[tokio::test]
async fn 网易云歌单全量分支真正切出第二页() {
    let http = Http::new().await;
    let songs = (1..=1001).map(wy_song).collect::<Vec<_>>();
    http.push(Reply::json("/weapi/v3/playlist/detail",json!({"code":200,"playlist":{"trackIds":(1..=1001).map(|id| json!({"id":id})).collect::<Vec<_>>(),"tracks":songs,"playCount":0,"name":"测试歌单","creator":{"nickname":"作者"}},"privileges":(1..=1001).map(|id| json!({"id":id,"maxbr":999000})).collect::<Vec<_>>()})));
    let env = environment(&http).await;
    let result = operation(&env, "wy")
        .songlist(IdPageRequest {
            id: "9".into(),
            page: 2,
        })
        .await
        .unwrap();
    assert_eq!(result.page.items.len(), 1);
    assert_eq!(result.page.items[0].key, "1001");
    assert_eq!(result.page.items[0].artists[0].id.as_deref(), Some("42"));
    assert_eq!(result.page.total, Some(1001));
    assert_eq!(result.page_size, 1000);
    assert!(!result.page.has_more);
    assert_eq!(http.count(), 1);
    http.drained();
}
#[tokio::test]
async fn 网易云歌单曲目不全时通过weapi补查当前分页() {
    let http = Http::new().await;
    http.push(Reply::json(
        "/weapi/v3/playlist/detail",
        json!({"code":200,"playlist":{"name":"测试歌单","trackIds":(1..=1002).map(|id| json!({"id":id})).collect::<Vec<_>>(),"tracks":[wy_song(1)]},"privileges":(1..=1002).map(|id| json!({"id":id,"maxbr":999000})).collect::<Vec<_>>()}),
    ));
    http.push(Reply::json(
        "/weapi/v3/song/detail",
        json!({"code":200,"songs":[wy_song(1001),wy_song(1002)],"privileges":[{"id":1001,"maxbr":999000},{"id":1002,"maxbr":999000}]}),
    ));
    let env = environment(&http).await;
    // 只旁观真实 AES 桥的第一层明文，不替换加密、HTTP 或 SDK 返回值。
    env.evaluate(
        "wy-payload-observer.js",
        r#"
            const wyPayloads = [];
            const originalAes = __host.aes;
            __host.aes = (...args) => {
                if (args[0] === 'encrypt' && Buffer.from(args[2]).toString() === '0CoJUm6Qyw8W8jud') {
                    wyPayloads.push(JSON.parse(Buffer.from(args[4]).toString()));
                }
                return originalAes(...args);
            };
            globalThis.readWyPayloads = () => wyPayloads;
        "#,
        CallOptions::default(),
    )
    .await
    .unwrap();
    let result = operation(&env, "wy")
        .songlist(IdPageRequest {
            id: "9".into(),
            page: 2,
        })
        .await
        .unwrap();
    assert_eq!(result.page_size, 1000);
    assert_eq!(result.page.total, Some(1002));
    assert_eq!(
        result
            .page
            .items
            .iter()
            .map(|track| track.key.as_str())
            .collect::<Vec<_>>(),
        ["1001", "1002"]
    );
    assert!(!result.page.has_more);
    assert!(result.info.author.is_none());
    let payloads = env
        .call("readWyPayloads", vec![], CallOptions::default())
        .await
        .unwrap();
    assert_eq!(payloads[0], json!({"id":"9","n":100000,"s":8}));
    assert_eq!(payloads[1]["ids"], "[1001,1002]");
    assert_eq!(payloads[1]["c"], "[{\"id\":1001},{\"id\":1002}]");
    let observed = http.state.observed.lock().unwrap();
    assert!(observed[0].0.ends_with("/weapi/v3/playlist/detail"));
    assert!(observed[1].0.ends_with("/weapi/v3/song/detail"));
    assert_eq!(observed.len(), 2);
    http.drained();
}

#[tokio::test]
async fn 网易云歌单补查详情容忍缺失或短权限数组() {
    for (detail, expected) in [
        (
            json!({"code":200,"songs":[wy_song(123),wy_song(124)]}),
            vec![],
        ),
        (
            json!({"code":200,"songs":[wy_song(123),wy_song(124)],"privileges":null}),
            vec![],
        ),
        (
            json!({"code":200,"songs":[wy_song(123),wy_song(124)],"privileges":[{"id":123,"maxbr":999000}]}),
            vec!["123"],
        ),
        (
            json!({"code":200,"songs":[wy_song(123),wy_song(124)],"privileges":[{"id":124,"maxbr":999000}]}),
            vec!["124"],
        ),
        (
            json!({"code":200,"songs":[wy_song(123),wy_song(124)],"privileges":[{"id":124,"maxbr":999000},{"id":123,"maxbr":999000}]}),
            vec!["123", "124"],
        ),
        (json!({"code":200,"privileges":[]}), vec![]),
    ] {
        let http = Http::new().await;
        http.push(Reply::json(
            "/weapi/v3/playlist/detail",
            json!({"code":200,"playlist":{"name":"测试歌单","trackIds":[{"id":123},{"id":124}],"tracks":[wy_song(123),wy_song(124)]}}),
        ));
        http.push(Reply::json("/weapi/v3/song/detail", detail));
        let env = environment(&http).await;
        let result = operation(&env, "wy")
            .songlist(IdPageRequest {
                id: "9".into(),
                page: 1,
            })
            .await
            .unwrap();
        assert_eq!(result.page.total, Some(2));
        assert_eq!(
            result
                .page
                .items
                .iter()
                .map(|track| track.key.as_str())
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(http.count(), 2);
        http.drained();
    }
}

#[tokio::test]
async fn 网易云空歌单和越界页不请求歌曲详情() {
    for (playlist, page, total) in [
        (json!({"name":"测试歌单"}), 1, 0),
        (json!({"name":"测试歌单","trackIds":[],"tracks":null}), 1, 0),
        (json!({"name":"测试歌单","trackIds":[{"id":123}]}), 2, 1),
    ] {
        let http = Http::new().await;
        http.push(Reply::json(
            "/weapi/v3/playlist/detail",
            json!({"code":200,"playlist":playlist}),
        ));
        let env = environment(&http).await;
        let result = operation(&env, "wy")
            .songlist(IdPageRequest {
                id: "9".into(),
                page,
            })
            .await
            .unwrap();
        assert!(result.page.items.is_empty());
        assert_eq!(result.page.total, Some(total));
        assert!(!result.page.has_more);
        assert_eq!(http.count(), 1);
        http.drained();
    }
}

#[tokio::test]
async fn 网易云歌单区分未找到与无效响应() {
    for (body, expected) in [
        (json!({"code":401}), ErrorCode::NotFound),
        (json!({"code":404}), ErrorCode::NotFound),
        (Value::Null, ErrorCode::Upstream),
        (json!({"code":200}), ErrorCode::Upstream),
    ] {
        let http = Http::new().await;
        http.push(Reply::json("/weapi/v3/playlist/detail", body));
        let env = environment(&http).await;
        let error = operation(&env, "wy")
            .songlist(IdPageRequest {
                id: "9".into(),
                page: 1,
            })
            .await
            .unwrap_err();
        assert_eq!(error.code, expected);
        assert_eq!(http.count(), 1);
        http.drained();
    }
}

#[tokio::test]
async fn qq私密歌单返回未找到而不是解析异常() {
    for (body, expected) in [
        (
            json!({"code":0,"subcode":4000,"msg":"check privacy error!"}),
            ErrorCode::NotFound,
        ),
        (
            json!({"code":0,"cdlist":[],"msg":"NOT FOUND"}),
            ErrorCode::NotFound,
        ),
        (
            json!({"code":0,"cdlist":null,"msg":"privacy"}),
            ErrorCode::NotFound,
        ),
        (json!({"code":0}), ErrorCode::Upstream),
        (Value::Null, ErrorCode::Upstream),
    ] {
        let http = Http::new().await;
        http.push(Reply::json("fcg_ucc_getcdinfo", body));
        let env = environment(&http).await;
        let error = operation(&env, "tx")
            .songlist(IdPageRequest {
                id: "9".into(),
                page: 1,
            })
            .await
            .unwrap_err();
        assert_eq!(error.code, expected);
        assert_eq!(http.count(), 1);
        http.drained();
    }
}

#[tokio::test]
async fn qq歌单缺失曲目列表或单曲嵌套字段不崩溃() {
    for (songlist, expected) in [
        (Value::Null, 0),
        (json!({}), 0),
        (
            json!([null,tx_song(),{"id":124,"mid":"124","title":"残缺曲目","album":null,"file":null,"singer":null}]),
            2,
        ),
    ] {
        let http = Http::new().await;
        http.push(Reply::json(
            "fcg_ucc_getcdinfo",
            json!({"code":0,"cdlist":[{"dissname":"测试歌单","desc":"","songlist":songlist}]}),
        ));
        let env = environment(&http).await;
        let result = operation(&env, "tx")
            .songlist(IdPageRequest {
                id: "9".into(),
                page: 1,
            })
            .await
            .unwrap();
        assert_eq!(result.page_size, 0);
        assert_eq!(result.page.items.len(), expected);
        for track in &result.page.items {
            track.validate_platform_result().unwrap();
        }
        assert_eq!(http.count(), 1);
        http.drained();
    }
}

#[tokio::test]
async fn 酷狗直接collection和gcid标识读取全局歌单() {
    for id in ["collection_9", "gcid_abc"] {
        let http = Http::new().await;
        if id.starts_with("gcid_") {
            http.push(Reply::json(
                "/v1/songlist/batch_decode",
                json!({"error_code":0,"data":{"list":[{"global_collection_id":"collection_9"}]}}),
            ));
        }
        http.push(Reply::json(
            "/special/info_v2?",
            json!({"error_code":0,"data":{"specialname":"测试歌单","songcount":1,"imgurl":"https://image.example.test/{size}","intro":"简介","nickname":"作者","playcount":100}}),
        ));
        http.push(Reply::json(
            "/special/song_v2?",
            json!({"error_code":0,"data":{"info":[{"hash":"abcdef0123"}]}}),
        ));
        let mut song = kg_info_song();
        if id.starts_with("collection_") {
            song["album_info"] = Value::Null;
            song["audio_info"]["filesize_flac"] = json!(0);
            song["audio_info"]["filesize_high"] = Value::Null;
        }
        http.push(Reply::json(
            "album_audio/audio",
            json!({"error_code":0,"data":[[null],[{}],[song]]}),
        ));
        let env = environment(&http).await;
        let result = operation(&env, "kg")
            .songlist(IdPageRequest {
                id: id.into(),
                page: 1,
            })
            .await
            .unwrap();
        assert_eq!(result.info.name, "测试歌单");
        assert_eq!(result.info.description.as_deref(), Some("简介"));
        assert_eq!(result.page_size, 0);
        assert_eq!(result.page.total, Some(1));
        assert_eq!(result.page.items.len(), 1);
        assert_eq!(result.page.items[0].key, "ABCDEF0123");
        result.page.items[0].validate_platform_result().unwrap();
        if id.starts_with("collection_") {
            assert!(result.page.items[0].album.is_none());
            assert_eq!(
                result.page.items[0].qualities,
                [Quality::K128, Quality::K320]
            );
        }
        let observed = http.state.observed.lock().unwrap();
        for endpoint in ["/special/info_v2?", "/special/song_v2?"] {
            assert!(
                observed.iter().any(|(url, _)| url.contains(endpoint)
                    && url.contains("global_specialid=collection_9"))
            );
        }
        if id.starts_with("gcid_") {
            let body: Value = serde_json::from_slice(&observed[0].1).unwrap();
            assert_eq!(body["data"][0], json!({"id":"gcid_abc","id_type":2}));
        }
        assert_eq!(observed.len(), if id.starts_with("gcid_") { 4 } else { 3 });
        http.drained();
    }
}

#[tokio::test]
async fn 酷狗gcid解码结果缺失或为空时返回未找到() {
    for body in [
        json!({"error_code":0}),
        json!({"error_code":0,"data":{}}),
        json!({"error_code":0,"data":{"list":null}}),
        json!({"error_code":0,"data":{"list":[]}}),
        json!({"error_code":0,"data":{"list":[null]}}),
        json!({"error_code":0,"data":{"list":[{}]}}),
        json!({"error_code":0,"data":{"list":[{"global_collection_id":""}]}}),
    ] {
        let http = Http::new().await;
        http.push(Reply::json("/v1/songlist/batch_decode", body));
        let env = environment(&http).await;
        let error = operation(&env, "kg")
            .songlist(IdPageRequest {
                id: "gcid_abc".into(),
                page: 1,
            })
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
        assert_eq!(http.count(), 1);
        http.drained();
    }
}

#[tokio::test]
async fn 酷狗special失效页面明确未找到且非文本不崩溃() {
    for (status, expected) in [
        (StatusCode::FOUND, ErrorCode::NotFound),
        (StatusCode::NOT_FOUND, ErrorCode::NotFound),
        (StatusCode::OK, ErrorCode::Upstream),
    ] {
        let http = Http::new().await;
        http.push(Reply::json("/special/single/9", json!({})).error(status, None));
        let env = environment(&http).await;
        let error = operation(&env, "kg")
            .songlist(IdPageRequest {
                id: "id_9".into(),
                page: 1,
            })
            .await
            .unwrap_err();
        assert_eq!(error.code, expected);
        assert_eq!(http.count(), 1);
        http.drained();
    }
}

#[tokio::test]
async fn 酷我歌单容忍缺失列表与音质字段() {
    for id in ["9", "digest-5__9"] {
        for musiclist in [
            Value::Null,
            json!([{"id":123,"name":"测试曲目","artist":"测试歌手","album":"测试专辑","duration":"201"}]),
            json!([{"id":123,"name":"测试曲目","artist":"测试歌手","album":"测试专辑","duration":"201","N_MINFO":123}]),
        ] {
            let http = Http::new().await;
            if id.starts_with("digest-5") {
                http.push(Reply::json(
                    "cont=ninfo",
                    json!({"child":[{"sourceid":"9"}]}),
                ));
            }
            let total = musiclist.as_array().map_or(0, Vec::len);
            http.push(Reply::json(
                "nplserver.kuwo.cn",
                json!({"result":"ok","rn":1000,"total":total,"title":"测试歌单","pic":"https://image.example.test/9","musiclist":musiclist}),
            ));
            let env = environment(&http).await;
            let result = operation(&env, "kw")
                .songlist(IdPageRequest {
                    id: id.into(),
                    page: 1,
                })
                .await
                .unwrap();
            assert_eq!(result.page.items.len(), total);
            assert_eq!(result.page.total, Some(total as u64));
            for track in &result.page.items {
                track.validate_platform_result().unwrap();
                assert!(track.qualities.is_empty());
            }
            assert_eq!(http.count(), if id.starts_with("digest-5") { 2 } else { 1 });
            http.drained();
        }
    }
}

#[tokio::test]
async fn 酷我digest五缺少真实歌单标识返回未找到() {
    let http = Http::new().await;
    http.push(Reply::json("cont=ninfo", json!({"child":[]})));
    let env = environment(&http).await;
    let error = operation(&env, "kw")
        .songlist(IdPageRequest {
            id: "digest-5__9".into(),
            page: 1,
        })
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::NotFound);
    assert_eq!(http.count(), 1);
    http.drained();
}

#[tokio::test]
async fn 咪咕歌单区分未找到与无效响应() {
    let list = json!({"code":"000000","data":{"songList":[],"totalCount":0}});
    let info = json!({"code":"000000","data":{"title":"测试歌单","imgItem":{"img":"https://image.example.test/9"},"opNumItem":{"playNum":0}}});
    for (list_body, info_body, expected) in [
        (json!({"code":"200002"}), info.clone(), ErrorCode::NotFound),
        (list.clone(), json!({"code":"200002"}), ErrorCode::NotFound),
        (list.clone(), json!({"code":"000000"}), ErrorCode::NotFound),
        (
            list.clone(),
            json!({"code":"000000","data":null}),
            ErrorCode::NotFound,
        ),
        (list.clone(), Value::Null, ErrorCode::Upstream),
        (
            list.clone(),
            json!({"code":"500000","msg":"server error"}),
            ErrorCode::Upstream,
        ),
        (list.clone(), json!({"code":500}), ErrorCode::Upstream),
        (json!({"code":"000000"}), info.clone(), ErrorCode::Upstream),
        (Value::Null, info, ErrorCode::Upstream),
    ] {
        let http = Http::new().await;
        let list_error = list_body["code"] != "000000" || list_body["data"].is_null();
        // 先完成有效的并行分支，避免失败返回时另一个响应尚未消费。
        http.push(
            Reply::json("resource/playlist/song", list_body)
                .delayed(Duration::from_millis(if list_error { 10 } else { 0 })),
        );
        http.push(
            Reply::json("resource/playlist/v2.0", info_body)
                .delayed(Duration::from_millis(if list_error { 0 } else { 10 })),
        );
        let env = environment(&http).await;
        let error = operation(&env, "mg")
            .songlist(IdPageRequest {
                id: "9".into(),
                page: 1,
            })
            .await
            .unwrap_err();
        assert_eq!(error.code, expected);
        assert_eq!(http.count(), 2);
        http.drained();
    }
}

#[tokio::test]
async fn 咪咕歌单缺失列表和可选资料返回空歌单() {
    for data in [
        json!({"totalCount":0}),
        json!({"totalCount":0,"songList":null}),
    ] {
        let http = Http::new().await;
        http.push(Reply::json(
            "resource/playlist/song",
            json!({"code":"000000","data":data}),
        ));
        http.push(Reply::json(
            "resource/playlist/v2.0",
            json!({"code":"000000","data":{"title":"测试歌单"}}),
        ));
        let env = environment(&http).await;
        let result = operation(&env, "mg")
            .songlist(IdPageRequest {
                id: "9".into(),
                page: 1,
            })
            .await
            .unwrap();
        assert_eq!(result.info.name, "测试歌单");
        assert!(result.info.cover.is_none());
        assert_eq!(result.page.total, Some(0));
        assert!(result.page.items.is_empty());
        assert!(!result.page.has_more);
        assert_eq!(http.count(), 2);
        http.drained();
    }
}

#[tokio::test]
async fn 网易云空曲目详情列表不发送请求() {
    let http = Http::new().await;
    http.push(Reply::json(
        "/weapi/v3/playlist/detail",
        json!({"code":200,"playlist":{"trackIds":[]}}),
    ));
    let env = environment(&http).await;
    let result = operation(&env, "wy")
        .board_tracks(IdPageRequest {
            id: "26".into(),
            page: 1,
        })
        .await
        .unwrap();
    assert!(result.page.items.is_empty());
    assert_eq!(result.page.total, Some(0));
    assert_eq!(http.count(), 1);
    http.drained();
}

#[tokio::test]
async fn 名称引用精确解析歌手不做模糊兜底缓存() {
    for platform in ["wy", "tx", "kg"] {
        let http = Http::new().await;
        http.push(if platform == "kg" {
            search_reply("kg")
        } else {
            singer_search_reply(platform)
        });
        seed_artist(&http, platform);
        let env = environment(&http).await;
        let mut artist = artist_ref(platform);
        artist.id = None;
        let result = operation(&env, platform)
            .artist(ArtistRequest { artist })
            .await
            .unwrap();
        assert_eq!(result.artist.id.as_deref(), Some("42"));
        http.drained();
    }
}

fn redirect_reply(from: &str, to: &str) -> Reply {
    let mut reply = Reply::text(from, Vec::new());
    reply.status = StatusCode::FOUND;
    reply.headers.push(("location".into(), to.into()));
    reply
}
#[tokio::test]
async fn 分享链接循环不重复访问任何已请求地址() {
    for platform in ["kg", "mg"] {
        for length in [1, 2] {
            let http = Http::new().await;
            let env = environment(&http).await;
            let urls = (0..length)
                .map(|index| format!("http://share.example.test/jump/{index}"))
                .collect::<Vec<_>>();
            for index in 0..length {
                http.push(redirect_reply(&urls[index], &urls[(index + 1) % length]));
            }
            let error = operation(&env, platform)
                .songlist(IdPageRequest {
                    id: urls[0].clone(),
                    page: 1,
                })
                .await
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::Upstream);
            assert_eq!(http.count(), length);
            http.drained();
        }
    }
}
#[tokio::test]
async fn 分享链接有界且跳转计数不侵入咪咕详情阶段() {
    for platform in ["kg", "mg"] {
        let http = Http::new().await;
        let env = environment(&http).await;
        for index in 0..4 {
            http.push(redirect_reply(
                &format!("http://share.example.test/jump/{index}"),
                &format!("http://share.example.test/jump/{}", index + 1),
            ));
        }
        assert_eq!(
            operation(&env, platform)
                .songlist(IdPageRequest {
                    id: "http://share.example.test/jump/0".into(),
                    page: 1
                })
                .await
                .unwrap_err()
                .code,
            ErrorCode::Upstream
        );
        assert_eq!(http.count(), 4);
        http.drained();
    }
    let http = Http::new().await;
    let env = environment(&http).await;
    for index in 0..3 {
        let to = if index == 2 {
            "https://music.migu.cn/v5/#/playlist?playlistId=9".into()
        } else {
            format!("http://share.example.test/jump/{}", index + 1)
        };
        http.push(redirect_reply(
            &format!("http://share.example.test/jump/{index}"),
            &to,
        ));
    }
    seed_songlist(&http, "mg");
    let result = operation(&env, "mg")
        .songlist(IdPageRequest {
            id: "http://share.example.test/jump/0".into(),
            page: 1,
        })
        .await
        .unwrap();
    assert_eq!(result.info.name, "测试歌单");
    assert_eq!(result.page.items.len(), 1);
    assert_eq!(http.count(), 5);
    http.drained();
}
#[tokio::test]
async fn qq歌手简介限流不会被吞成详情成功() {
    let http = Http::new().await;
    let env = environment(&http).await;
    seed_artist(&http, "tx");
    let desc = http.state.replies.lock().unwrap().pop_back().unwrap();
    http.push(
        desc.error(StatusCode::TOO_MANY_REQUESTS, Some("3"))
            .delayed(Duration::from_millis(10)),
    );
    let error = operation(&env, "tx")
        .artist(ArtistRequest {
            artist: artist_ref("tx"),
        })
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::RateLimited);
    assert_eq!(error.retry_after_ms, Some(3000));
    assert_eq!(http.count(), 2);
    http.drained();
}
#[tokio::test]
async fn 酷我波点歌单资料保留限流而不是丢失错误码() {
    for source in ["4", "5"] {
        let http = Http::new().await;
        let env = environment(&http).await;
        http.push(Reply::json(
            "/9/musicList",
            json!({"code":200,"data":{"list":[],"pageSize":1000,"total":0}}),
        ));
        http.push(
            Reply::json(
                if source == "4" {
                    "/api/service/playlist/info/"
                } else {
                    "/api/ucenter/users/pub/"
                },
                json!({}),
            )
            .error(StatusCode::TOO_MANY_REQUESTS, Some("2"))
            .delayed(Duration::from_millis(10)),
        );
        let error = operation(&env,"kw").songlist(IdPageRequest {id:format!("https://h5app.kuwo.cn/m/bodian/collection.html?uid=9&playlistId=9&source={source}"),page:1}).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::RateLimited);
        assert_eq!(error.retry_after_ms, Some(2000));
        assert_eq!(http.count(), 2);
        http.drained();
    }
}
#[tokio::test]
async fn 酷狗链式歌单限流不自动回落另一接口() {
    let http = Http::new().await;
    let env = environment(&http).await;
    http.push(Reply::json(
        "/schain/transfer",
        json!({"error_code":0,"data":{"id":"9"}}),
    ));
    http.push(Reply::text(
        "m.kugou.com/share/",
        r#"var phpParam = {"specialname":"测试歌单","nickname":"作者","count":3};"#,
    ));
    http.push(
        Reply::json("get_other_list_file", json!({}))
            .error(StatusCode::TOO_MANY_REQUESTS, Some("2"))
            .delayed(Duration::from_millis(10)),
    );
    let error = operation(&env, "kg")
        .songlist(IdPageRequest {
            id: "http://m.kugou.com/share/?chain=abc".into(),
            page: 1,
        })
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::RateLimited);
    assert_eq!(error.retry_after_ms, Some(2000));
    assert_eq!(http.count(), 3);
    http.drained();
}
#[tokio::test]
async fn 酷狗分享链大页长不伪装整包并保留真实页码() {
    for page in [1, 2] {
        let http = Http::new().await;
        let env = environment(&http).await;
        http.push(Reply::json("/schain/transfer",json!({"error_code":0,"data":{"list":[{"hash":"abcdef0123"}],"info":{"name":"测试歌单","username":"作者","count":20001}}})));
        http.push(track_reply("kg"));
        let result = operation(&env, "kg")
            .songlist(IdPageRequest {
                id: "http://m.kugou.com/share/?chain=abc".into(),
                page,
            })
            .await
            .unwrap();
        assert_eq!(result.page_size, 10000);
        assert_eq!(result.page.total, Some(20001));
        assert!(result.page.has_more);
        assert_eq!(result.page.items.len(), 1);
        assert!(
            http.state.observed.lock().unwrap()[0]
                .0
                .contains(&format!("&page={page}&"))
        );
        assert_eq!(http.count(), 2);
        http.drained();
    }
}
#[tokio::test]
async fn 酷狗分享码与多段整包不受历史页长和内部页码误导() {
    for aggregate in [false, true] {
        let http = Http::new().await;
        let env = environment(&http).await;
        let id = if aggregate {
            let id = "http://share.example.test/list?pagesize=90&page=1";
            http.push(Reply::json(id,json!({"errcode":0,"info":{"0":{"count":100,"name":"测试歌单","pic":"https://image.example.test/9","list_create_username":"作者"}}})));
            for (page, limit) in [(1, 90), (2, 10)] {
                http.push(Reply::json(&format!("pagesize={limit}&page={page}"),json!({"error_code":0,"data":{"list":{"info":vec![json!({"hash":"abcdef0123"});limit]}}})));
            }
            id
        } else {
            http.push(Reply::json("t.kugou.com/command/",json!({"error_code":0,"data":{"info":{"type":4,"count":1,"name":"测试歌单","username":"作者"},"list":[{"hash":"abcdef0123"}]}})));
            "9"
        };
        http.push(track_reply("kg"));
        let result = operation(&env, "kg")
            .songlist(IdPageRequest {
                id: id.into(),
                page: 2,
            })
            .await
            .unwrap();
        assert_eq!(result.page_size, 0);
        assert_eq!(result.info.name, "测试歌单");
        assert!(result.page.items.is_empty());
        assert!(!result.page.has_more);
        assert_eq!(http.count(), if aggregate { 4 } else { 2 });
        http.drained();
    }
}
