#![cfg(target_os = "linux")]
//! 所有请求都经过真实飞牛插件进程，宿主能力由本地 Unix Socket 实现。

#[path = "support/mock.rs"]
mod mock;

use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use lxsc_proto::{Quality, header, host::*, path};
use mock::{Fixture, ORIGIN, PASSWORD, SERVER_ID, TOKEN, failure, picture, success};
use reqwest::{Method, RequestBuilder, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const MOUNT: &str = "/fnmusic";
const TRACK: &str = "tr-fa-local-1";

fn guid(kind: &str, id: &str) -> String {
    hex::encode(&Sha256::digest(format!("lxsc:fnmusic:{kind}:{id}"))[..16])
}
fn get(f: &Fixture, token: &str, path: &str) -> RequestBuilder {
    f.request(Method::GET, path, token, MOUNT)
}
fn post(f: &Fixture, token: &str, path: &str, body: Value) -> RequestBuilder {
    f.request(Method::POST, path, token, MOUNT).json(&body)
}
async fn local(f: &Fixture, token: &str) -> Result<Value> {
    success(get(f, token, "/music/api/v1/track/list")).await
}
async fn delivered(request: RequestBuilder, cover: bool) -> Result<String> {
    let response = request.send().await?;
    let status = response.status();
    ensure!(status == StatusCode::OK, "交付指令失败：{status}");
    ensure!(
        response.headers()["cache-control"] == "no-store",
        "交付指令未禁用缓存"
    );
    ensure!(
        response.headers()["referrer-policy"] == "no-referrer",
        "交付指令缺少引用来源策略"
    );
    let name = if cover {
        header::DELIVER_COVER
    } else {
        header::DELIVER
    };
    let ticket = response
        .headers()
        .get(name)
        .context("没有宿主交付指令")?
        .to_str()?
        .to_owned();
    ensure!(
        response.bytes().await?.is_empty(),
        "插件不能自行输出媒体字节"
    );
    Ok(ticket)
}
fn sample_body(name: &str) -> Value {
    match name {
        "info" | "settings" | "users_list" | "playback_now_playing" | "catalog_boards" => json!({}),
        "auth_verify" => json!({"method":"password","username":"alice","password":PASSWORD}),
        "catalog_track" | "catalog_board" => json!({"id":TRACK}),
        "catalog_tracks" => json!({"ids":[TRACK]}),
        "catalog_search_tracks" | "catalog_search_artists" | "catalog_search_albums" => {
            json!({"query":"远程","platforms":["fa"],"page":1,"limit":10})
        }
        "catalog_artist" => {
            json!({"artist":{"platform":"fa","id":"remote-artist","name":"远程歌手"}})
        }
        "catalog_artist_albums" => {
            json!({"artist":{"platform":"fa","id":"remote-artist","name":"远程歌手"},"page":1})
        }
        "catalog_artist_tracks" => {
            json!({"artist":{"platform":"fa","id":"remote-artist","name":"远程歌手"},"limit":50})
        }
        "catalog_album" => {
            json!({"album":{"platform":"fa","id":"remote-album","name":"remote测试专辑","artist":"远程歌手"}})
        }
        "catalog_songlists" | "catalog_songlist_tags" => json!({"platform":"fa","page":1}),
        "catalog_songlist" => json!({"platform":"fa","id":"songlist-1","page":1}),
        "catalog_lyric" => json!({"trackId":TRACK}),
        "catalog_lyric_find" => json!({"artist":"歌手","title":"标题"}),
        "library_contains" => json!({"userId":1,"trackIds":[TRACK]}),
        "library_search" => json!({"query":"本地","limit":100,"offset":0}),
        "playlists_get" | "playlists_delete" => json!({"userId":1,"id":"pl-alice"}),
        "playlists_create" => {
            json!({"userId":1,"name":"能力契约歌单","public":false,"trackIds":[TRACK]})
        }
        "playlists_update" => json!({"userId":1,"id":"pl-alice","name":"能力契约改名"}),
        "playlists_tracks_replace" | "playlists_tracks_remove" => {
            json!({"userId":1,"id":"pl-alice","trackIds":[TRACK]})
        }
        "playlists_tracks_add" => {
            json!({"userId":1,"id":"pl-alice","trackIds":["tr-fa-local-3"],"at":"start"})
        }
        "playlists_cover_put" => {
            json!({"userId":1,"contentType":"image/png","dataB64":STANDARD.encode(picture())})
        }
        "stars_set" => {
            json!({"userId":1,"starred":true,"items":[{"kind":"track","trackId":TRACK}]})
        }
        "ratings_set" => json!({"userId":1,"trackId":TRACK,"rating":5}),
        "queue_put" => {
            json!({"userId":1,"queue":{"trackIds":[TRACK],"currentId":TRACK,"positionMs":100,"changedAt":1,"changedBy":"能力测试"}})
        }
        "playback_report" => {
            json!({"userId":1,"trackId":TRACK,"event":"played","client":"能力测试","sessionKey":"contract"})
        }
        "history_recent" | "history_frequent" => json!({"userId":1,"limit":10}),
        "playback_prepare" => {
            json!({"userId":1,"trackId":TRACK,"delivery":"auto","purpose":"stream","record":true,"client":{"name":"能力测试"}})
        }
        "cover_prepare" => json!({"userId":1,"target":{"trackId":TRACK},"size":120}),
        "storage_get" | "storage_delete" => json!({"keys":["contract/a"]}),
        "storage_put" => json!({"items":[{"key":"contract/b","value":{"测试":true}}]}),
        "storage_list" => json!({"prefix":"contract/","limit":1}),
        _ => json!({"userId":1}),
    }
}

#[tokio::test]
async fn mock_host_sock_覆盖全部八个能力域的请求响应类型() -> Result<()> {
    let mut f = Fixture::start().await?;
    f.data
        .lock()
        .unwrap()
        .storage
        .insert("contract/a".into(), json!({"值":1}));
    macro_rules! check {
        ($(($name:ident, $method:ident, $endpoint:ident, $request:ty, $response:ty)),+ $(,)?) => {
            $( {
                let body: $request = serde_json::from_value(sample_body(stringify!($name)))?;
                let response = f.host_client.request(Method::$method, format!("http://socket.invalid{}", path::host::$endpoint))
                    .bearer_auth(TOKEN).header(header::REQUEST_ID, "capability-contract").json(&body).send().await?;
                ensure!(response.status().is_success(), "模拟能力 {} 不可用", stringify!($name));
                let _: $response = response.json().await.context(stringify!($name))?;
            } )+
        };
    }
    lxsc_proto::for_each_host_endpoint!(check);
    let paths: std::collections::HashSet<_> = f
        .data
        .lock()
        .unwrap()
        .calls
        .iter()
        .map(|(path, _, _)| path.split('/').next().unwrap().to_owned())
        .collect();
    for domain in [
        "info", "auth", "catalog", "library", "playback", "cover", "storage",
    ] {
        ensure!(paths.contains(domain), "缺少能力域 {domain}");
    }
    f.stop().await
}

#[tokio::test]
async fn 全部端点方法白名单公共响应与宿主转发头严格分离() -> Result<()> {
    let mut f = Fixture::start().await?;
    let response = get(&f, "", "/trimcon").send().await?;
    ensure!(
        response.headers()["cache-control"] == "no-store"
            && response.headers()["referrer-policy"] == "no-referrer",
        "trimcon 安全头缺失"
    );
    ensure!(
        response.headers()["content-type"] == "text/plain; charset=utf-8",
        "trimcon 类型错误"
    );
    ensure!(
        response.text().await? == SERVER_ID,
        "trimcon 必须复用宿主服务器标识"
    );
    ensure!(
        success(get(&f, "", "/music/api/v1/sys/config")).await?["serverGUID"] == SERVER_ID,
        "服务器标识不一致"
    );
    ensure!(
        success(get(&f, "", "/music/api/v1/initialization/state")).await?["initialized"] == true,
        "初始化状态错误"
    );
    for &(methods, path) in lxsc_plugin_fnmusic::ENDPOINTS {
        let path = path.replace("{guid}", &guid("track", TRACK));
        let response = f.request(Method::PUT, &path, "", MOUNT).send().await?;
        ensure!(
            response.status() == StatusCode::METHOD_NOT_ALLOWED,
            "端点 {path} 未限制方法"
        );
        if matches!(
            path.as_str(),
            "/trimcon"
                | "/music/api/v1/initialization/state"
                | "/music/api/v1/sys/config"
                | "/music/api/v1/user/password-login"
        ) {
            continue;
        }
        for method in methods.split('|') {
            let response = f
                .request(Method::from_bytes(method.as_bytes())?, &path, "", MOUNT)
                .send()
                .await?;
            ensure!(
                response.status() == StatusCode::UNAUTHORIZED,
                "端点 {path} 没有要求登录"
            );
            if method == "HEAD" {
                ensure!(response.bytes().await?.is_empty(), "HEAD 不能有正文");
            }
        }
    }
    failure(
        get(&f, "", "/music/api/v1/no-such-route"),
        StatusCode::NOT_FOUND,
        false,
    )
    .await?;
    failure(
        get(&f, "", "/fnmusic/music/api/v1/user/me"),
        StatusCode::NOT_FOUND,
        false,
    )
    .await?;
    let response = f.client.get("http://socket.invalid/trimcon").send().await?;
    ensure!(
        response.status() == StatusCode::UNAUTHORIZED,
        "服务套接字必须验证宿主插件令牌"
    );
    ensure!(
        f.data
            .lock()
            .unwrap()
            .calls
            .iter()
            .all(|(_, _, request_id)| request_id.starts_with("mock-req-")),
        "客户端宿主调用缺少请求关联"
    );
    f.stop().await
}

#[tokio::test]
async fn 明文摘要登录与_cookie_bearer_原始令牌兼容但不接受冲突或查询令牌() -> Result<()> {
    let mut f = Fixture::start().await?;
    let response = f
        .request(
            Method::POST,
            "/music/api/v1/user/password-login",
            "",
            "/nested/fnmusic",
        )
        .json(&json!({"username":" alice ","password":PASSWORD}))
        .send()
        .await?;
    ensure!(response.status() == StatusCode::OK, "明文登录失败");
    let cookie = response.headers()["set-cookie"].to_str()?.to_owned();
    ensure!(
        cookie.contains("Path=/nested/fnmusic/music;")
            && cookie.contains("HttpOnly")
            && cookie.contains("SameSite=Strict")
            && cookie.ends_with("Secure"),
        "Cookie 没有跟随可信挂载/HTTPS"
    );
    let value: Value = response.json().await?;
    let token = value["data"]["userToken"]
        .as_str()
        .context("登录令牌缺失")?;
    ensure!(token.len() == 64, "会话令牌强度不足");
    let digest_token = f.login("alice", true).await?;
    let user_guid = value["data"]["user"]["guid"].clone();
    for builder in [
        get(&f, token, "/music/api/v1/user/me"),
        get(&f, "", "/music/api/v1/user/me").header("authorization", token),
        get(&f, "", "/music/api/v1/user/me").header("authorization", format!("bEaReR {token}")),
        get(&f, "", "/music/api/v1/user/me")
            .header("cookie", format!("other=x; music-token={token}")),
    ] {
        ensure!(
            success(builder).await?["guid"] == user_guid,
            "兼容令牌的用户身份不一致"
        );
    }
    failure(
        get(&f, token, "/music/api/v1/user/me")
            .header("cookie", format!("music-token={digest_token}")),
        StatusCode::UNAUTHORIZED,
        false,
    )
    .await?;
    failure(
        get(&f, "", &format!("/music/api/v1/user/me?token={token}")),
        StatusCode::UNAUTHORIZED,
        false,
    )
    .await?;
    failure(
        get(&f, "", "/music/api/v1/user/me").header("cookie", "music-token=%FF"),
        StatusCode::UNAUTHORIZED,
        false,
    )
    .await?;
    {
        let data = f.data.lock().unwrap();
        let methods: Vec<_> = data
            .calls
            .iter()
            .filter(|(path, _, _)| path == "auth/verify")
            .map(|(_, body, _)| body["method"].as_str().unwrap())
            .collect();
        ensure!(
            methods == ["password", "sha256"],
            "没有使用宿主规定的凭据类型"
        );
        ensure!(
            data.storage
                .values()
                .all(|value| !value.to_string().contains(PASSWORD)),
            "口令不能写入私有存储"
        );
    }
    f.stop().await
}

#[tokio::test]
async fn 最新用户名角色与凭证版本逐请求复核并能销毁注销或删除用户会话() -> Result<()> {
    let mut f = Fixture::start().await?;
    let token = f.login("alice", false).await?;
    {
        let mut data = f.data.lock().unwrap();
        let user = data.users.get_mut(&1).unwrap();
        user.name = "改名用户".into();
        user.is_admin = true;
    }
    let user = success(get(&f, &token, "/music/api/v1/user/me")).await?;
    ensure!(
        user["name"] == "改名用户" && user["role"] == "admin" && user["guid"] == guid("user", "1"),
        "会话缓存了旧角色或旧用户名"
    );
    f.data
        .lock()
        .unwrap()
        .users
        .get_mut(&1)
        .unwrap()
        .credential_version = "v2".into();
    for _ in 0..2 {
        failure(
            get(&f, &token, "/music/api/v1/user/me"),
            StatusCode::UNAUTHORIZED,
            false,
        )
        .await?;
    }
    let token = f.login("改名用户", false).await?;
    let response = post(&f, &token, "/music/api/v1/user/logout", json!({}))
        .send()
        .await?;
    ensure!(
        response.status() == StatusCode::OK
            && response.headers()["set-cookie"]
                .to_str()?
                .contains("Max-Age=0"),
        "注销没有清 Cookie"
    );
    failure(
        get(&f, &token, "/music/api/v1/user/me"),
        StatusCode::UNAUTHORIZED,
        false,
    )
    .await?;
    let token = f.login("bob", false).await?;
    f.data.lock().unwrap().deleted_users.insert(2);
    failure(
        get(&f, &token, "/music/api/v1/user/me"),
        StatusCode::UNAUTHORIZED,
        false,
    )
    .await?;
    f.stop().await
}

#[tokio::test]
async fn 登录限频映射重试秒数且每用户只保留最近十个会话() -> Result<()> {
    let mut f = Fixture::start().await?;
    let response = post(
        &f,
        "",
        "/music/api/v1/user/password-login",
        json!({"username":"limited","password":PASSWORD}),
    )
    .send()
    .await?;
    ensure!(
        response.status() == StatusCode::TOO_MANY_REQUESTS
            && response.headers()["retry-after"] == "2",
        "限频没有向上取整 Retry-After"
    );
    let value: Value = response.json().await?;
    ensure!(
        value["code"] == 429 && value["data"].is_null(),
        "限频错误壳不正确"
    );
    let mut tokens = Vec::new();
    for _ in 0..11 {
        tokens.push(f.login("alice", false).await?);
    }
    failure(
        get(&f, &tokens[0], "/music/api/v1/user/me"),
        StatusCode::UNAUTHORIZED,
        false,
    )
    .await?;
    for token in &tokens[1..] {
        success(get(&f, token, "/music/api/v1/user/me")).await?;
    }
    f.stop().await
}

#[tokio::test]
async fn 写请求只信任宿主同源上下文并拒绝重复源跨站与无效正文() -> Result<()> {
    let mut f = Fixture::start().await?;
    let token = f.login("alice", false).await?;
    let body = json!({"name":"同源歌单"});
    success(
        post(&f, &token, "/music/api/v1/playlist/create", body.clone())
            .header("origin", ORIGIN)
            .header("sec-fetch-site", "same-origin"),
    )
    .await?;
    for builder in [
        post(&f, &token, "/music/api/v1/playlist/create", body.clone())
            .header("origin", "https://evil.invalid")
            .header("x-forwarded-host", "evil.invalid"),
        post(&f, &token, "/music/api/v1/playlist/create", body.clone())
            .header("origin", ORIGIN)
            .header("origin", ORIGIN),
        post(&f, &token, "/music/api/v1/playlist/create", body.clone())
            .header("origin", ORIGIN)
            .header("sec-fetch-site", "cross-site"),
    ] {
        failure(builder, StatusCode::FORBIDDEN, false).await?;
    }
    failure(
        f.request(Method::POST, "/music/api/v1/playlist/create", &token, MOUNT)
            .header("content-type", "application/x-www-form-urlencoded")
            .body("name=test"),
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        false,
    )
    .await?;
    for body in ["null", "[]", "{}{}", "{", "{\"name\":\"a\",\"name\":\"b\"}"] {
        failure(
            f.request(Method::POST, "/music/api/v1/playlist/create", &token, MOUNT)
                .header("content-type", "application/json")
                .body(body),
            StatusCode::BAD_REQUEST,
            false,
        )
        .await?;
    }
    failure(
        post(
            &f,
            &token,
            "/music/api/v1/playlist/create",
            json!({"name":"x".repeat(101)}),
        ),
        StatusCode::BAD_REQUEST,
        false,
    )
    .await?;
    failure(
        f.request(Method::POST, "/music/api/v1/playlist/create", &token, MOUNT)
            .header("content-type", "application/json")
            .body("x".repeat(129 * 1024)),
        StatusCode::BAD_REQUEST,
        false,
    )
    .await?;
    ensure!(
        f.data.lock().unwrap().playlists.len() == 4,
        "拒绝的写请求仍产生业务副作用"
    );
    f.stop().await
}

#[tokio::test]
async fn 私有歌单增改删前插保序去重全移除与版本冲突() -> Result<()> {
    let mut f = Fixture::start().await?;
    let token = f.login("alice", false).await?;
    local(&f, &token).await?;
    let remote = success(get(&f, &token, "/music/api/v1/search/track?q=远程")).await?;
    let first = remote["list"][0]["guid"].as_str().unwrap();
    let second = remote["list"][1]["guid"].as_str().unwrap();
    let created = success(post(
        &f,
        &token,
        "/music/api/v1/playlist/create",
        json!({"name":" 初始歌单 ","userId":2,"public":true}),
    ))
    .await?;
    let playlist_guid = created["guid"].as_str().unwrap();
    let host_id = {
        let data = f.data.lock().unwrap();
        let playlist = data
            .playlists
            .values()
            .find(|playlist| guid("playlist", &playlist.id) == playlist_guid)
            .unwrap();
        ensure!(
            playlist.owner_id == 1 && !playlist.public && playlist.name == "初始歌单",
            "创建接受了伪造身份或公开状态"
        );
        playlist.id.clone()
    };
    let local_guid = guid("track", TRACK);
    ensure!(
        success(post(
            &f,
            &token,
            "/music/api/v1/playlist/add-track",
            json!({"guid":playlist_guid,"trackGUIDs":[local_guid]})
        ))
        .await?["added"]
            == 1,
        "初始加入失败"
    );
    ensure!(
        success(post(
            &f,
            &token,
            "/music/api/v1/playlist/add-track",
            json!({"guid":playlist_guid,"trackGUIDs":[second,first,second,local_guid]})
        ))
        .await?["added"]
            == 2,
        "新增没有去重"
    );
    ensure!(
        f.data.lock().unwrap().playlists[&host_id]
            .track_ids
            .as_ref()
            .unwrap()
            == &["tr-fa-remote-2", "tr-fa-remote-1", TRACK],
        "新增没有前插或保序"
    );
    let detail = success(get(
        &f,
        &token,
        &format!("/music/api/v1/playlist/detail?guid={playlist_guid}"),
    ))
    .await?;
    success(post(
        &f,
        &token,
        "/music/api/v1/playlist/edit",
        json!({"guid":playlist_guid,"name":"改名歌单","coverId":detail["coverId"],"public":true}),
    ))
    .await?;
    ensure!(
        !f.data.lock().unwrap().playlists[&host_id].public,
        "编辑擅自改成公开"
    );
    let revision = detail["revision"].as_u64().unwrap();
    failure(
        post(
            &f,
            &token,
            "/music/api/v1/playlist/add-track",
            json!({"guid":playlist_guid,"trackGUIDs":[first],"expectedRevision":revision-1}),
        ),
        StatusCode::CONFLICT,
        false,
    )
    .await?;
    ensure!(
        success(post(
            &f,
            &token,
            "/music/api/v1/playlist/remove-track",
            json!({"guid":playlist_guid,"trackGUIDs":[first],"expectedRevision":revision})
        ))
        .await?["removed"]
            == 1,
        "带版本移除失败"
    );
    {
        let mut data = f.data.lock().unwrap();
        let playlist = data.playlists.get_mut(&host_id).unwrap();
        playlist.track_ids = Some(vec![TRACK.into(), TRACK.into(), "tr-fa-remote-2".into()]);
        playlist.track_count = 3;
    }
    ensure!(
        success(post(
            &f,
            &token,
            "/music/api/v1/playlist/remove-track",
            json!({"guid":playlist_guid,"trackGUIDs":[local_guid]})
        ))
        .await?["removed"]
            == 2,
        "移除没有删除所有重复位置"
    );
    success(post(
        &f,
        &token,
        "/music/api/v1/playlist/delete",
        json!({"guid":playlist_guid}),
    ))
    .await?;
    failure(
        get(
            &f,
            &token,
            &format!("/music/api/v1/playlist/detail?guid={playlist_guid}"),
        ),
        StatusCode::NOT_FOUND,
        false,
    )
    .await?;
    f.stop().await
}

#[tokio::test]
async fn 资料库歌单权限与批量失败不允许映射绕过或部分写入() -> Result<()> {
    let mut f = Fixture::start().await?;
    let alice = f.login("alice", false).await?;
    let bob = f.login("bob", false).await?;
    let own = guid("playlist", "pl-alice");
    let other = guid("playlist", "pl-bob");
    let public = guid("playlist", "pl-public");
    success(get(&f, &alice, "/music/api/v1/playlist/list")).await?;
    success(get(&f, &bob, "/music/api/v1/playlist/list")).await?;
    failure(
        get(
            &f,
            &alice,
            &format!("/music/api/v1/playlist/detail?guid={other}"),
        ),
        StatusCode::NOT_FOUND,
        false,
    )
    .await?;
    failure(
        post(
            &f,
            &alice,
            "/music/api/v1/playlist/edit",
            json!({"guid":public,"name":"越权"}),
        ),
        StatusCode::FORBIDDEN,
        false,
    )
    .await?;
    failure(
        get(
            &f,
            &alice,
            &format!("/music/api/v1/playlist/batch-detail?guids={own},{other}"),
        ),
        StatusCode::NOT_FOUND,
        false,
    )
    .await?;
    ensure!(
        success(get(
            &f,
            &alice,
            &format!("/music/api/v1/playlist/batch-detail?guids={own},{public}")
        ))
        .await?["total"]
            == 2,
        "批量详情缺条目"
    );
    local(&f, &alice).await?;
    local(&f, &bob).await?;
    let private_track = guid("track", "tr-fa-local-2");
    failure(
        get(
            &f,
            &alice,
            &format!("/music/api/v1/track/metadata?guid={private_track}"),
        ),
        StatusCode::NOT_FOUND,
        false,
    )
    .await?;
    let before = f.data.lock().unwrap().playlists["pl-alice"].clone();
    failure(
        post(
            &f,
            &alice,
            "/music/api/v1/playlist/add-track",
            json!({"guid":own,"trackGUIDs":[guid("track", TRACK),private_track]}),
        ),
        StatusCode::NOT_FOUND,
        false,
    )
    .await?;
    ensure!(
        f.data.lock().unwrap().playlists["pl-alice"] == before,
        "无权曲目引发了部分写入"
    );
    for (guids, status) in [
        (json!([]), StatusCode::BAD_REQUEST),
        (json!(["bad"]), StatusCode::NOT_FOUND),
        (
            json!(vec![guid("track", TRACK); 2001]),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        failure(
            post(
                &f,
                &alice,
                "/music/api/v1/playlist/add-track",
                json!({"guid":own,"trackGUIDs":guids}),
            ),
            status,
            false,
        )
        .await?;
    }
    f.stop().await
}

#[tokio::test]
async fn 资料库排序先于分页并给出可反解曲目歌手专辑与安全音频元数据() -> Result<()> {
    let mut f = Fixture::start().await?;
    let token = f.login("alice", false).await?;
    for path in [
        "/music/api/v1/user/me",
        "/music/api/v1/sys/info",
        "/music/api/v1/settings/server",
        "/music/api/v1/shared-library/list",
        "/music/api/v1/task/list",
        "/music/api/v1/genre/list",
    ] {
        success(get(&f, &token, path)).await?;
    }
    let page = success(get(
        &f,
        &token,
        "/music/api/v1/track/list?sort=name,desc&page=2&size=1",
    ))
    .await?;
    ensure!(
        page["total"] == 2 && page["list"][0]["guid"] == guid("track", TRACK),
        "分页发生在排序之前"
    );
    let all = local(&f, &token).await?;
    ensure!(
        all["list"].as_array().unwrap().len() == 2,
        "资料库包含其他用户的私有曲目"
    );
    let track_guid = all["list"][0]["guid"].as_str().unwrap();
    let album_guid = all["list"][0]["album"]["guid"].as_str().unwrap();
    let artist_guid = all["list"][0]["artists"][0]["guid"].as_str().unwrap();
    for path in [
        format!("/music/api/v1/track/metadata?guid={track_guid}"),
        format!("/music/api/v1/track/audio-info?guid={track_guid}"),
        format!("/music/api/v1/download/track/detail?trackGUID={track_guid}"),
    ] {
        let value = success(get(&f, &token, &path)).await?;
        ensure!(
            value["track"]["hasLyric"] == true
                && value["audioSpec"].get("size").is_none()
                && !value.to_string().contains("extra"),
            "音频元数据猜测了未知信息或泄漏私有字段"
        );
    }
    for path in [
        "/music/api/v1/album/list".into(),
        "/music/api/v1/artist/list".into(),
        format!("/music/api/v1/album/detail?guid={album_guid}"),
        format!("/music/api/v1/artist/detail?guid={artist_guid}"),
        format!("/music/api/v1/track/album-detail/list?albumGUID={album_guid}"),
        format!("/music/api/v1/track/artist-detail/list?artistGUID={artist_guid}"),
        format!("/music/api/v1/album/artist-detail/list?artistGUID={artist_guid}"),
        format!(
            "/music/api/v1/track/playlist-detail/list?playlistGUID={}",
            guid("playlist", "pl-alice")
        ),
    ] {
        if path.contains("playlist-detail") {
            success(get(&f, &token, "/music/api/v1/playlist/list")).await?;
        }
        success(get(&f, &token, &path)).await?;
    }
    ensure!(
        success(get(
            &f,
            &token,
            "/music/api/v1/track/list?genreGUID=unknown"
        ))
        .await?["total"]
            == 0,
        "不存在的流派不应返回整个资料库"
    );
    f.stop().await
}

#[tokio::test]
async fn 搜索全局分页仅返回页授权且同用户其他会话也无法猜测远程曲目() -> Result<()> {
    let mut f = Fixture::start().await?;
    let token = f.login("alice", false).await?;
    let other = f.login("alice", true).await?;
    let page = success(get(
        &f,
        &token,
        "/music/api/v1/search/track?q=远程&page=2&size=1",
    ))
    .await?;
    let second = page["list"][0]["guid"].as_str().unwrap();
    ensure!(
        page["total"] == 2 && second == guid("track", "tr-fa-remote-2"),
        "搜索页未使用合并后的全局分页"
    );
    success(get(
        &f,
        &token,
        &format!("/music/api/v1/track/metadata?guid={second}"),
    ))
    .await?;
    failure(
        get(
            &f,
            &other,
            &format!("/music/api/v1/track/metadata?guid={second}"),
        ),
        StatusCode::NOT_FOUND,
        false,
    )
    .await?;
    failure(
        get(
            &f,
            &token,
            &format!(
                "/music/api/v1/track/metadata?guid={}",
                guid("track", "tr-fa-remote-1")
            ),
        ),
        StatusCode::NOT_FOUND,
        false,
    )
    .await?;
    ensure!(
        !f.data
            .lock()
            .unwrap()
            .storage
            .contains_key(&format!("guid/v1/{}", guid("track", "tr-fa-remote-1"))),
        "未返回页仍写入了曲目授权映射"
    );
    for path in [
        "/music/api/v1/search/album?q=remote",
        "/music/api/v1/search/artist?q=远程",
        "/music/api/v1/search/playlist?q=pl",
        "/music/api/v1/search/suggest?q=测试",
    ] {
        success(get(&f, &token, path)).await?;
    }
    let empty = success(get(&f, &token, "/music/api/v1/search/track?q=%20%20")).await?;
    ensure!(empty["total"] == 0, "空关键词未返回空结果");
    failure(
        get(&f, &token, "/music/api/v1/search/track?q=a%0Ab"),
        StatusCode::BAD_REQUEST,
        false,
    )
    .await?;
    {
        let data = f.data.lock().unwrap();
        ensure!(
            data.calls
                .iter()
                .filter(|(path, _, _)| path.starts_with("catalog/search/"))
                .all(|(_, body, _)| body["page"] == 1),
            "客户端页数被误作远端平台页数"
        );
        ensure!(
            data.calls
                .iter()
                .filter(|(path, _, _)| path == "catalog/lyric")
                .all(|(_, body, _)| body["cachedOnly"] == true
                    || body["trackId"] == "tr-fa-remote-2"),
            "搜索提前获取了上游歌词"
        );
    }
    f.stop().await
}

#[tokio::test]
async fn 本地搜索不授予撤权后的临时权限且上游失败保留本地匹配() -> Result<()> {
    let mut f = Fixture::start().await?;
    let token = f.login("alice", false).await?;
    f.data.lock().unwrap().fail_search = true;
    let local = success(get(&f, &token, "/music/api/v1/search/track?q=local-1")).await?;
    ensure!(local["total"] == 1, "上游错误抹掉了本地搜索");
    let track_guid = local["list"][0]["guid"].as_str().unwrap();
    f.data.lock().unwrap().playlists.remove("pl-alice");
    failure(
        get(
            &f,
            &token,
            &format!("/music/api/v1/track/metadata?guid={track_guid}"),
        ),
        StatusCode::NOT_FOUND,
        false,
    )
    .await?;
    failure(
        get(&f, &token, "/music/api/v1/search/track?q=no-local-result"),
        StatusCode::BAD_GATEWAY,
        false,
    )
    .await?;
    f.stop().await
}

#[tokio::test]
async fn 上游超时仍保留权限内的本地搜索而无结果返回超时() -> Result<()> {
    let mut f = Fixture::start().await?;
    let token = f.login("alice", false).await?;
    f.data.lock().unwrap().search_delay_ms = 8500;
    ensure!(
        success(get(&f, &token, "/music/api/v1/search/track?q=local-1")).await?["total"] == 1,
        "超时抹掉了本地结果"
    );
    failure(
        get(&f, &token, "/music/api/v1/search/track?q=missing"),
        StatusCode::GATEWAY_TIMEOUT,
        false,
    )
    .await?;
    f.stop().await
}

#[tokio::test]
async fn 完整引用持久化后重启能反解详情子曲目与封面且不恢复搜索曲目授权() -> Result<()> {
    let mut f = Fixture::start().await?;
    {
        let mut data = f.data.lock().unwrap();
        data.remote_artist.avatar = Some("https://images.invalid/artist".into());
        data.remote_artist.album_count = Some(7);
        data.remote_album.cover = Some("https://images.invalid/album".into());
        data.remote_album.publish_time = Some(1700000000000);
        data.remote_album.track_count = Some(9);
    }
    let token = f.login("alice", false).await?;
    let album =
        success(get(&f, &token, "/music/api/v1/search/album?q=remote")).await?["list"][0].clone();
    let artist =
        success(get(&f, &token, "/music/api/v1/search/artist?q=远程")).await?["list"][0].clone();
    let track =
        success(get(&f, &token, "/music/api/v1/search/track?q=远程")).await?["list"][0].clone();
    let album_guid = album["guid"].as_str().unwrap();
    let artist_guid = artist["guid"].as_str().unwrap();
    {
        let data = f.data.lock().unwrap();
        ensure!(
            data.storage[&format!("guid/v1/{album_guid}")]["album"]["publishTime"]
                == 1700000000000i64,
            "专辑完整引用丢失"
        );
        ensure!(
            data.storage[&format!("guid/v1/{artist_guid}")]["artist"]["avatar"]
                == "https://images.invalid/artist",
            "歌手完整引用丢失"
        );
    }
    f.restart().await?;
    let token = f.login("alice", false).await?;
    failure(
        get(
            &f,
            &token,
            &format!(
                "/music/api/v1/track/metadata?guid={}",
                track["guid"].as_str().unwrap()
            ),
        ),
        StatusCode::NOT_FOUND,
        false,
    )
    .await?;
    for (kind, view) in [("album", &album), ("artist", &artist)] {
        let resource_guid = view["guid"].as_str().unwrap();
        ensure!(
            success(get(
                &f,
                &token,
                &format!("/music/api/v1/{kind}/detail?guid={resource_guid}")
            ))
            .await?["guid"]
                == resource_guid,
            "重启改变引用入口 GUID"
        );
        delivered(
            get(&f, &token, "/music/static/cover")
                .query(&[("coverId", view["coverId"].as_str().unwrap())]),
            true,
        )
        .await?;
        let key = if kind == "album" {
            "albumGUID"
        } else {
            "artistGUID"
        };
        ensure!(
            success(get(
                &f,
                &token,
                &format!("/music/api/v1/track/{kind}-detail/list?{key}={resource_guid}")
            ))
            .await?["total"]
                == 2,
            "重启后没有公共目录子曲目"
        );
    }
    success(get(
        &f,
        &token,
        &format!("/music/api/v1/album/artist-detail/list?artistGUID={artist_guid}"),
    ))
    .await?;
    {
        let data = f.data.lock().unwrap();
        ensure!(
            data.calls
                .iter()
                .any(|(path, body, _)| path == "cover/prepare"
                    && body["target"]["album"]["publishTime"] == 1700000000000i64),
            "封面准备没有使用完整持久引用"
        );
    }
    f.stop().await
}

#[tokio::test]
async fn 无原始_id_引用经重启与平台补全仍能列出歌手专辑子曲目() -> Result<()> {
    let mut f = Fixture::start().await?;
    {
        let mut data = f.data.lock().unwrap();
        data.remote_artist.id = None;
        data.remote_album.id = None;
        data.remote_album.artist_id = None;
    }
    let token = f.login("alice", false).await?;
    let artist =
        success(get(&f, &token, "/music/api/v1/search/artist?q=远程")).await?["list"][0].clone();
    let album =
        success(get(&f, &token, "/music/api/v1/search/album?q=remote")).await?["list"][0].clone();
    f.restart().await?;
    let token = f.login("bob", false).await?;
    for (kind, view, key) in [
        ("artist", artist, "artistGUID"),
        ("album", album, "albumGUID"),
    ] {
        let resource_guid = view["guid"].as_str().unwrap();
        success(get(
            &f,
            &token,
            &format!("/music/api/v1/{kind}/detail?guid={resource_guid}"),
        ))
        .await?;
        let list = success(get(
            &f,
            &token,
            &format!("/music/api/v1/track/{kind}-detail/list?{key}={resource_guid}"),
        ))
        .await?;
        ensure!(
            list["total"] == 2,
            "无 ID 的 {kind} 因子曲目补全 ID 被错误过滤"
        );
    }
    f.stop().await
}

#[tokio::test]
async fn 歌词合并偏移事件上报收藏与历史均由宿主能力承接() -> Result<()> {
    let mut f = Fixture::start().await?;
    let token = f.login("alice", false).await?;
    local(&f, &token).await?;
    let track_guid = guid("track", TRACK);
    let lyrics = success(get(
        &f,
        &token,
        &format!("/music/api/v1/lyric/list?trackGUID={track_guid}"),
    ))
    .await?;
    ensure!(
        lyrics["list"][0]["offset"] == 125
            && lyrics["list"][0]["content"]
                .as_str()
                .unwrap()
                .contains("[00:01.234]译文歌词"),
        "歌词偏移或译文格式错误"
    );
    success(post(
        &f,
        &token,
        "/music/api/v1/favorite-track/create",
        json!({"trackGUID":track_guid}),
    ))
    .await?;
    ensure!(
        success(get(&f, &token, "/music/api/v1/favorite-track/list")).await?["list"][0]["isFavorite"]
            == true,
        "收藏列表没有反映宿主收藏"
    );
    let events = json!({"sessionKey":"listen-1","durationMs":2300,"playedAt":1700000000000i64,"events":[{"eventType":"track_play","payload":{"trackGUID":track_guid}},{"eventType":"ignored"}]});
    for _ in 0..2 {
        success(post(
            &f,
            &token,
            "/music/api/v1/event/report",
            events.clone(),
        ))
        .await?;
    }
    success(post(&f, &token, "/music/api/v1/event/report", json!({"events":[{"event":"played","payload":{"trackGUID":track_guid,"sessionKey":"listen-2"}}]}))).await?;
    let history = success(get(&f, &token, "/music/api/v1/play-history/list")).await?;
    ensure!(history["total"] == 2, "上报历史没有依会话防重");
    let reports = f.data.lock().unwrap().reports.clone();
    ensure!(
        reports.len() == 5
            && reports[0].event == PlaybackEvent::Started
            && reports[1].duration_ms == Some(2300)
            && reports[4].duration_ms == Some(120234),
        "事件参数没有正确翻译"
    );
    ensure!(
        reports
            .iter()
            .all(|report| report.user_id == 1 && report.client == "飞牛音乐"),
        "上报采用了客户端伪造身份"
    );
    success(post(
        &f,
        &token,
        "/music/api/v1/favorite-track/delete",
        json!({"trackGUID":track_guid}),
    ))
    .await?;
    ensure!(
        success(get(&f, &token, "/music/api/v1/favorite-track/list")).await?["total"] == 0,
        "取消收藏失败"
    );
    f.stop().await
}

#[tokio::test]
async fn 音频流_get_head_只返回交付票据并记录播放不接受质量身份覆盖() -> Result<()> {
    let mut f = Fixture::start().await?;
    let token = f.login("alice", false).await?;
    local(&f, &token).await?;
    let track_guid = guid("track", TRACK);
    for method in [Method::GET, Method::HEAD] {
        delivered(
            f.request(
                method.clone(),
                &format!("/music/api/v1/track/stream/{track_guid}"),
                &token,
                MOUNT,
            ),
            false,
        )
        .await?;
        delivered(
            f.request(
                method,
                &format!(
                    "/music/api/v1/track/stream?guid={track_guid}&quality=flac&userId=2&proxy=false"
                ),
                &token,
                MOUNT,
            ),
            false,
        )
        .await?;
    }
    {
        let data = f.data.lock().unwrap();
        let calls: Vec<_> = data
            .calls
            .iter()
            .filter(|(path, _, _)| path == "playback/prepare")
            .collect();
        ensure!(
            calls.len() == 4
                && calls
                    .iter()
                    .enumerate()
                    .all(|(index, (_, body, _))| body["purpose"] == "stream"
                        && body["record"] == (index < 2)
                        && body["quality"].is_null()
                        && body["userId"] == 1
                        && body["delivery"] == "auto"),
            "流播放准备参数错误"
        );
    }
    f.stop().await
}

#[tokio::test]
async fn 原味_transcode_控制与双挂载_m3u8_不准备音频或产生任务() -> Result<()> {
    let mut f = Fixture::start().await?;
    let token = f.login("alice", false).await?;
    local(&f, &token).await?;
    let track_guid = guid("track", TRACK);
    ensure!(
        success(get(
            &f,
            &token,
            &format!("/music/api/v1/track/transcode?guid={track_guid}")
        ))
        .await?["transcoded"]
            == false,
        "原味准备伪装成转码"
    );
    for path in [
        "/music/api/v1/track/transcode",
        "/music/api/v1/track/transcode/heartbeat",
        "/music/api/v1/track/transcode/quit",
    ] {
        success(post(&f, &token, path, json!({"guid":track_guid}))).await?;
    }
    for mount in ["", "/nested/fnmusic"] {
        let path = format!("/music/api/v1/track/hls/{track_guid}/preset.m3u8");
        let response = f.request(Method::GET, &path, &token, mount).send().await?;
        ensure!(
            response.status() == StatusCode::OK
                && response.headers()["content-type"] == "application/vnd.apple.mpegurl",
            "原味清单返回类型错误"
        );
        let length = response.headers()["content-length"].clone();
        let text = response.text().await?;
        ensure!(
            text.contains("#EXT-X-TARGETDURATION:121")
                && text.contains("#EXTINF:120.234,")
                && text.contains(&format!(
                    "\n{mount}/music/api/v1/track/stream/{track_guid}\n"
                )),
            "清单时长或挂载地址不正确"
        );
        let head = f.request(Method::HEAD, &path, &token, mount).send().await?;
        ensure!(
            head.status() == StatusCode::OK
                && head.headers()["content-length"] == length
                && head.bytes().await?.is_empty(),
            "清单 HEAD 不一致"
        );
    }
    ensure!(
        f.data.lock().unwrap().issued.is_empty(),
        "原味控制或清单提前取音频/计播放"
    );
    f.data
        .lock()
        .unwrap()
        .tracks
        .get_mut(TRACK)
        .unwrap()
        .duration_ms = 0;
    failure(
        get(
            &f,
            &token,
            &format!("/music/api/v1/track/transcode?guid={track_guid}"),
        ),
        StatusCode::UNPROCESSABLE_ENTITY,
        false,
    )
    .await?;
    for (method, path) in [
        (
            Method::POST,
            "/music/api/v1/download/track/transcode/prepare",
        ),
        (Method::GET, "/music/api/v1/download/track/transcode/status"),
        (Method::GET, "/music/api/v1/download/track/transcode/file"),
    ] {
        failure(
            f.request(method, path, &token, MOUNT)
                .json(&json!({"guid":track_guid})),
            StatusCode::NOT_IMPLEMENTED,
            false,
        )
        .await?;
    }
    success(post(
        &f,
        &token,
        "/music/api/v1/download/track/transcode/delete",
        json!({}),
    ))
    .await?;
    failure(
        post(
            &f,
            &token,
            "/music/api/v1/download/track/transcode/delete",
            json!({"downloadId":"missing"}),
        ),
        StatusCode::NOT_FOUND,
        false,
    )
    .await?;
    f.stop().await
}

#[tokio::test]
async fn 下载基线只由_get_建立同会话续传传递_if_range_并采用实际格式文件名() -> Result<()> {
    let mut f = Fixture::start().await?;
    let token = f.login("alice", false).await?;
    let other = f.login("alice", false).await?;
    local(&f, &token).await?;
    let track_guid = guid("track", TRACK);
    let path = format!("/music/api/v1/download/track?guid={track_guid}");
    delivered(f.request(Method::HEAD, &path, &token, MOUNT), false).await?;
    failure(
        get(&f, &token, &path).header("range", "bytes=50-"),
        StatusCode::RANGE_NOT_SATISFIABLE,
        true,
    )
    .await?;
    let response = get(&f, &token, &path).send().await?;
    ensure!(
        response.headers()[header::DELIVER_DISPOSITION]
            .to_str()?
            .ends_with("%2Eflac"),
        "下载扩展名不是实际格式"
    );
    ensure!(
        response.headers().contains_key(header::DELIVER) && response.bytes().await?.is_empty(),
        "下载没有返回交付指令"
    );
    let detail = success(get(
        &f,
        &token,
        &format!("/music/api/v1/download/track/detail?trackGUID={track_guid}"),
    ))
    .await?;
    ensure!(
        detail["audioSpec"]["format"] == "flac" && detail["audioSpec"]["size"] == 1000,
        "下载详情没有用实际资源基线"
    );
    delivered(
        get(&f, &token, &path).header("range", "bytes=50-100"),
        false,
    )
    .await?;
    failure(
        get(&f, &other, &path).header("range", "bytes=50-"),
        StatusCode::RANGE_NOT_SATISFIABLE,
        true,
    )
    .await?;
    failure(
        get(&f, &token, &path)
            .header("range", "bytes=50-")
            .header("if-range", "\"wrong\""),
        StatusCode::RANGE_NOT_SATISFIABLE,
        true,
    )
    .await?;
    {
        let data = f.data.lock().unwrap();
        let prepare: Vec<_> = data
            .calls
            .iter()
            .filter(|(path, _, _)| path == "playback/prepare")
            .collect();
        ensure!(
            prepare.len() == 3
                && prepare
                    .iter()
                    .all(|(_, body, _)| body["purpose"] == "download" && body["record"] == false),
            "下载提前取票据或计播放"
        );
        ensure!(
            prepare[0].1["delivery"] == "auto"
                && prepare[1].1["delivery"] == "auto"
                && prepare[2].1["delivery"] == "proxy"
                && prepare[2].1["ifRange"] == "\"file-v1\"",
            "续传必须显式请求代理并向宿主传递基线校验值"
        );
    }
    f.stop().await
}

#[tokio::test]
async fn 下载准备后摘要格式长度质量_etag_不一致均丢票据且不输出交付头() -> Result<()> {
    let mut f = Fixture::start().await?;
    let original = f.data.lock().unwrap().media.clone();
    for field in [
        "digest",
        "format",
        "length",
        "quality",
        "etag",
        "redirect",
        "empty-digest",
    ] {
        f.data.lock().unwrap().media = original.clone();
        let token = f.login("alice", false).await?;
        local(&f, &token).await?;
        let path = format!("/music/api/v1/download/track?guid={}", guid("track", TRACK));
        delivered(get(&f, &token, &path), false).await?;
        {
            let mut data = f.data.lock().unwrap();
            match field {
                "digest" => data.media.digest = "changed".into(),
                "format" => data.media.content_type = "audio/mpeg".into(),
                "length" => data.media.length = Some(1001),
                "quality" => data.media.quality = Quality::K128,
                "etag" => data.media.etag = Some("\"file-v2\"".into()),
                "redirect" => data.media.delivery = MediaDelivery::Redirect,
                _ => data.media.digest.clear(),
            }
        }
        let before = f.data.lock().unwrap().issued.len();
        let expected = match field {
            "redirect" => StatusCode::RANGE_NOT_SATISFIABLE,
            "empty-digest" => StatusCode::BAD_GATEWAY,
            _ => StatusCode::PRECONDITION_FAILED,
        };
        failure(
            get(&f, &token, &path).header("range", "bytes=10-"),
            expected,
            true,
        )
        .await?;
        ensure!(
            f.data.lock().unwrap().issued.len() == before + 1,
            "{field} 没有覆盖签票后拒绝路径"
        );
    }
    f.stop().await
}

#[tokio::test]
async fn 下载模糊基线弱校验值重复范围与越界均拒绝且有效日期允许续传() -> Result<()> {
    let mut f = Fixture::start().await?;
    let token = f.login("alice", false).await?;
    local(&f, &token).await?;
    let path = format!("/music/api/v1/download/track?guid={}", guid("track", TRACK));
    delivered(get(&f, &token, &path), false).await?;
    f.data.lock().unwrap().media.digest = "new-version".into();
    delivered(get(&f, &token, &path), false).await?;
    failure(
        get(&f, &token, &path).header("range", "bytes=10-"),
        StatusCode::RANGE_NOT_SATISFIABLE,
        true,
    )
    .await?;
    let date = "Sun, 27 Oct 2024 03:33:20 GMT";
    {
        let mut data = f.data.lock().unwrap();
        data.media.etag = Some("W/\"weak\"".into());
        data.media.last_modified = Some(date.into());
    }
    let token = f.login("alice", false).await?;
    delivered(get(&f, &token, &path), false).await?;
    delivered(
        get(&f, &token, &path)
            .header("range", "bytes=10-")
            .header("if-range", date),
        false,
    )
    .await?;
    for range in [
        "bytes=-10",
        "bytes=10-2",
        "bytes=0-1,5-6",
        "bytes=18446744073709551616-",
        "bytes=1000-",
    ] {
        failure(
            get(&f, &token, &path).header("range", range),
            StatusCode::RANGE_NOT_SATISFIABLE,
            true,
        )
        .await?;
    }
    failure(
        get(&f, &token, &path)
            .header("range", "bytes=10-")
            .header("range", "bytes=20-"),
        StatusCode::RANGE_NOT_SATISFIABLE,
        true,
    )
    .await?;
    f.data.lock().unwrap().media.last_modified = None;
    let token = f.login("alice", false).await?;
    delivered(get(&f, &token, &path), false).await?;
    failure(
        get(&f, &token, &path).header("range", "bytes=10-"),
        StatusCode::RANGE_NOT_SATISFIABLE,
        true,
    )
    .await?;
    f.stop().await
}

#[tokio::test]
async fn 封面交付按目标及三档尺寸翻译且支持旧版本与上传不透明_id() -> Result<()> {
    let mut f = Fixture::start().await?;
    let token = f.login("alice", false).await?;
    let tracks = local(&f, &token).await?;
    let playlists = success(get(&f, &token, "/music/api/v1/playlist/list")).await?;
    let track = &tracks["list"][0];
    let album = &track["album"];
    let artist = &track["artists"][0];
    let uploaded = success(
        f.request(
            Method::POST,
            "/music/api/v1/static/cover/playlist",
            &token,
            MOUNT,
        )
        .header("content-type", "image/png")
        .body(picture()),
    )
    .await?;
    let cover_guid = uploaded["coverId"].as_str().unwrap();
    ensure!(
        cover_guid.len() == 32
            && f.data
                .lock()
                .unwrap()
                .storage
                .contains_key(&format!("guid/v1/{cover_guid}")),
        "宿主不透明封面 ID 没有映射为持久 GUID"
    );
    for (view, key, size, expected) in [
        (track, "trackId", "100", 120),
        (album, "album", "150", 160),
        (artist, "artist", "200", 640),
        (&playlists["list"][0], "playlistId", "", 640),
    ] {
        delivered(
            get(&f, &token, "/music/static/cover").query(&[
                ("coverId", view["coverId"].as_str().unwrap()),
                ("size", size),
            ]),
            true,
        )
        .await?;
        let call = f
            .data
            .lock()
            .unwrap()
            .calls
            .iter()
            .rev()
            .find(|(path, _, _)| path == "cover/prepare")
            .unwrap()
            .1
            .clone();
        ensure!(
            !call["target"][key].is_null() && call["size"] == expected,
            "封面目标或尺寸没有翻译"
        );
    }
    delivered(
        get(
            &f,
            &token,
            &format!(
                "/music/api/v1/static/cover?coverId=track_{}",
                guid("track", TRACK)
            ),
        ),
        true,
    )
    .await?;
    delivered(
        get(
            &f,
            &token,
            &format!("/music/static/cover?coverId={cover_guid}"),
        ),
        true,
    )
    .await?;
    let bob = f.login("bob", false).await?;
    failure(
        get(
            &f,
            &bob,
            &format!("/music/static/cover?coverId={cover_guid}"),
        ),
        StatusCode::NOT_FOUND,
        false,
    )
    .await?;
    failure(
        get(
            &f,
            &token,
            &format!(
                "/music/static/cover?coverId=track_{}_v1-BAD",
                guid("track", TRACK)
            ),
        ),
        StatusCode::NOT_FOUND,
        false,
    )
    .await?;
    f.stop().await
}

#[tokio::test]
async fn 上传完整_png_jpeg_单文件表单并拒绝伪造截断多文件跨站与过大正文() -> Result<()> {
    let mut f = Fixture::start().await?;
    let token = f.login("alice", false).await?;
    let form = reqwest::multipart::Form::new()
        .text("unused", "兼容普通字段")
        .part(
            "file",
            reqwest::multipart::Part::bytes(picture())
                .file_name("cover.png")
                .mime_str("image/png")?,
        );
    success(
        f.request(
            Method::POST,
            "/music/api/v1/static/cover/playlist",
            &token,
            MOUNT,
        )
        .multipart(form),
    )
    .await?;
    let mut jpeg = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 2).write_to(&mut jpeg, image::ImageFormat::Jpeg)?;
    success(
        f.request(
            Method::POST,
            "/music/api/v1/static/cover/playlist",
            &token,
            MOUNT,
        )
        .header("content-type", "image/jpeg")
        .body(jpeg.into_inner()),
    )
    .await?;
    for (data, expected) in [
        (b"<svg/>".to_vec(), StatusCode::UNSUPPORTED_MEDIA_TYPE),
        (b"\x89PNG\r\n\x1a\n".to_vec(), StatusCode::BAD_REQUEST),
        (vec![0; 5 * 1024 * 1024 + 1], StatusCode::BAD_REQUEST),
    ] {
        failure(
            f.request(
                Method::POST,
                "/music/api/v1/static/cover/playlist",
                &token,
                MOUNT,
            )
            .header("content-type", "image/png")
            .body(data),
            expected,
            false,
        )
        .await?;
    }
    let form = reqwest::multipart::Form::new()
        .part(
            "file",
            reqwest::multipart::Part::bytes(picture()).file_name("a.png"),
        )
        .part(
            "file",
            reqwest::multipart::Part::bytes(picture()).file_name("b.png"),
        );
    failure(
        f.request(
            Method::POST,
            "/music/api/v1/static/cover/playlist",
            &token,
            MOUNT,
        )
        .multipart(form),
        StatusCode::BAD_REQUEST,
        false,
    )
    .await?;
    failure(f.request(Method::POST, "/music/api/v1/static/cover/playlist", &token, MOUNT).header("content-type", "multipart/form-data; boundary=missing").body("--missing\r\nContent-Disposition: form-data; name=\"file\"; filename=\"bad.png\"\r\n\r\ntruncated"), StatusCode::BAD_REQUEST, false).await?;
    failure(
        f.request(
            Method::POST,
            "/music/api/v1/static/cover/playlist",
            &token,
            MOUNT,
        )
        .header("content-type", "image/png")
        .header("sec-fetch-site", "cross-site")
        .body(picture()),
        StatusCode::FORBIDDEN,
        false,
    )
    .await?;
    ensure!(
        f.data.lock().unwrap().covers.len() == 2,
        "无效图片仍到达宿主上传能力"
    );
    f.stop().await
}
