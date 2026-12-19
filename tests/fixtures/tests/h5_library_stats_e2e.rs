#![cfg(target_os = "linux")]
//! 真实宿主、平台进程、服务进程与 Cookie 网页接口的 H5 联调；没有任何公网依赖。

use std::{env, fs, io::Cursor, os::unix::fs::PermissionsExt, path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use image::{DynamicImage, ImageFormat};
use lxsc_host::{
    Host,
    config::Config,
    db::{Db, now_ms},
    plugins::supervisor::PluginState,
};
use lxsc_proto::{LINUX_AMD64, LINUX_ARM64, Manifest};
use reqwest::{Client, Method, RequestBuilder, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::time::{sleep, timeout};

const PASSWORD: &str = "h5-integration-admin-password";
const PLATFORM: &str = "fixture-library-platform";
const SERVICE: &str = "fixture-library-service";

struct Fixture {
    directory: TempDir,
    host: Host,
    client: Client,
    root: String,
}

fn stage(dir: &Path, manifest: &str, binary: &str) -> Result<()> {
    let mut manifest: Manifest = serde_json::from_str(manifest)?;
    manifest.version = env!("CARGO_PKG_VERSION").into();
    manifest.validate()?;
    let target = match env::consts::ARCH {
        "x86_64" => LINUX_AMD64,
        "aarch64" => LINUX_ARM64,
        other => anyhow::bail!("没有 {other} 的测试插件"),
    };
    let root = dir
        .join("plugins")
        .join(manifest.kind.directory())
        .join(&manifest.id);
    let executable = root.join(&manifest.entry[target]);
    fs::create_dir_all(executable.parent().context("夹具缺少入口目录")?)?;
    fs::copy(binary, &executable)?;
    fs::set_permissions(executable, fs::Permissions::from_mode(0o755))?;
    fs::write(root.join("plugin.json"), serde_json::to_vec(&manifest)?)?;
    Ok(())
}

async fn start() -> Result<Fixture> {
    let directory = tempfile::Builder::new()
        .prefix("lxsc-h5-")
        .tempdir_in("/tmp")?;
    stage(
        directory.path(),
        include_str!("../library-platform/plugin.json"),
        env!("CARGO_BIN_EXE_fixture-library-platform"),
    )?;
    stage(
        directory.path(),
        include_str!("../library-service/plugin.json"),
        env!("CARGO_BIN_EXE_fixture-library-service"),
    )?;
    let db = Db::open(directory.path()).await?;
    db.set_setting("showBoards", "false").await?;
    db.set_setting("searchSources", "[\"fa\"]").await?;
    drop(db);
    let host = Host::start(Config {
        listen: "127.0.0.1:0".into(),
        data_dir: directory.path().to_owned(),
        admin_password: PASSWORD.into(),
        ..Config::default()
    })
    .await?;
    let ready = timeout(Duration::from_secs(15), async {
        loop {
            if [PLATFORM, SERVICE].iter().all(|id| {
                host.supervisor()
                    .status(id)
                    .is_some_and(|status| status.state == PluginState::Ready)
            }) {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    if ready.is_err() {
        host.shutdown().await?;
        anyhow::bail!("H5 测试插件未就绪");
    }
    let root = format!("http://{}", host.local_addr());
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(50))
        .build()?;
    Ok(Fixture {
        directory,
        host,
        client,
        root,
    })
}

async fn success(request: RequestBuilder) -> Result<Value> {
    let response = request.send().await?;
    let status = response.status();
    let text = response.text().await?;
    ensure!(status.is_success(), "请求失败 {status}：{text}");
    Ok(serde_json::from_str(&text)?)
}
async fn failure(request: RequestBuilder, status: StatusCode, code: &str) -> Result<Value> {
    let response = request.send().await?;
    let actual = response.status();
    let text = response.text().await?;
    ensure!(actual == status, "状态应为 {status}，实际 {actual}：{text}");
    let value: Value = serde_json::from_str(&text)?;
    ensure!(value["error"]["code"] == code, "错误码应为 {code}：{text}");
    Ok(value)
}
fn service(f: &Fixture, capability: &str, body: Value) -> RequestBuilder {
    f.client
        .post(format!("{}/h5-test/rest/h5/{capability}", f.root))
        .json(&body)
}
fn web(f: &Fixture, cookie: &str, method: Method, path: &str) -> RequestBuilder {
    f.client
        .request(method, format!("{}/web/api{path}", f.root))
        .header("cookie", cookie)
        .header("content-type", "application/json")
}
async fn login(f: &Fixture, name: &str, password: &str) -> Result<String> {
    let response = f
        .client
        .post(format!("{}/web/api/auth/login", f.root))
        .json(&json!({"username":name,"password":password}))
        .send()
        .await?;
    ensure!(response.status() == StatusCode::OK, "网页登录失败");
    ensure!(
        response.headers()["cache-control"] == "no-store",
        "网页登录缺少不缓存响应头"
    );
    let cookie = response
        .headers()
        .get("set-cookie")
        .context("登录没有设置 Cookie")?
        .to_str()?
        .split(';')
        .next()
        .context("Cookie 格式错误")?
        .to_owned();
    ensure!(cookie.starts_with("lxsc_session="), "登录 Cookie 名称错误");
    Ok(cookie)
}
fn no_extra(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().all(no_extra),
        Value::Object(object) => !object.contains_key("extra") && object.values().all(no_extra),
        _ => true,
    }
}
fn image_bytes(format: ImageFormat) -> Result<Vec<u8>> {
    let mut bytes = Cursor::new(Vec::new());
    DynamicImage::new_rgb8(4, 3).write_to(&mut bytes, format)?;
    Ok(bytes.into_inner())
}
async fn prepare(f: &Fixture) -> Result<()> {
    for key in 1..=5 {
        let value = success(service(
            f,
            "catalog/track",
            json!({"id":format!("tr-fa-song-{key}")}),
        ))
        .await?;
        ensure!(no_extra(&value), "平台私有字段泄漏给服务插件");
    }
    Ok(())
}
fn playlist_id(value: &Value) -> Result<String> {
    Ok(value["playlist"]["id"]
        .as_str()
        .context("缺少歌单 ID")?
        .to_owned())
}

#[tokio::test]
async fn 真实服务经_host_sock_调满十八项资料库与四项上报能力() -> Result<()> {
    let f = start().await?;
    let result: Result<()> = async {
        failure(service(&f, "playlists/create", json!({"userId":1,"name":"预检拒绝","trackIds":["tr-fa-song-1"]})), StatusCode::NOT_FOUND, "not_found").await?;
        prepare(&f).await?;
        let db = Db::open(f.directory.path()).await?;
        db.main_read(|tx| {
            ensure!(tx.query_row("SELECT count(*) FROM tracks", [], |row| row.get::<_, i64>(0))? == 0, "浏览缓存不应提前写长期元数据");
            Ok(())
        }).await?;
        let created = success(service(&f, "playlists/create", json!({"userId":1,"name":"宿主测试歌单","public":false,"trackIds":["tr-fa-song-1","tr-fa-song-2"]}))).await?;
        let id = playlist_id(&created)?;
        ensure!(created["playlist"]["trackCount"] == 2 && created["playlist"]["durationMs"] == 240000 && created["playlist"].get("trackIds").is_none(), "创建歌单输出形状错误");
        let tracks = success(service(&f, "library/tracks", json!({"userId":1}))).await?;
        ensure!(tracks["ids"] == json!(["tr-fa-song-1","tr-fa-song-2"]), "资料库聚合错误");
        let contains = success(service(&f, "library/contains", json!({"userId":1,"trackIds":["tr-fa-song-2","tr-fa-song-5","tr-fa-song-2"]}))).await?;
        ensure!(contains["ids"] == json!(["tr-fa-song-2"]), "contains 未按请求序去重");
        let search = success(service(&f, "library/search", json!({"query":"离线","limit":1,"offset":0}))).await?;
        ensure!(search["items"].as_array().context("搜索没有公共曲目")?.len() == 1 && no_extra(&search), "本地搜索未执行分页或泄漏 extra");
        let listed = success(service(&f, "playlists/list", json!({"userId":1}))).await?;
        ensure!(listed["items"].as_array().unwrap().len() == 1 && listed["items"][0].get("trackIds").is_none(), "歌单列表输出错误");
        let got = success(service(&f, "playlists/get", json!({"userId":1,"id":id}))).await?;
        ensure!(got["playlist"]["trackIds"] == json!(["tr-fa-song-1","tr-fa-song-2"]), "get 没有返回有序 IDs");
        let cover = success(service(&f, "playlists/cover/put", json!({"userId":1,"contentType":"image/jpeg","dataB64":STANDARD.encode(&image_bytes(ImageFormat::Jpeg)?)}))).await?;
        let updated = success(service(&f, "playlists/update", json!({"userId":1,"id":id,"name":"改名","coverId":cover["coverId"],"public":true}))).await?;
        ensure!(updated["playlist"]["name"] == "改名" && updated["playlist"]["revision"] == created["playlist"]["revision"], "资料更新不应改变曲目摘要");
        let replaced = success(service(&f, "playlists/tracks/replace", json!({"userId":1,"id":id,"trackIds":["tr-fa-song-2","tr-fa-song-1","tr-fa-song-1"],"expectedRevision":created["playlist"]["revision"]}))).await?;
        ensure!(replaced["playlist"]["trackCount"] == 3, "替换必须保留重复项");
        failure(service(&f, "playlists/tracks/replace", json!({"userId":1,"id":id,"trackIds":[],"expectedRevision":created["playlist"]["revision"]})), StatusCode::CONFLICT, "conflict").await?;
        let added = success(service(&f, "playlists/tracks/add", json!({"userId":1,"id":id,"trackIds":["tr-fa-song-3","tr-fa-song-3","tr-fa-song-1"],"at":"start"}))).await?;
        ensure!(added["added"] == 1, "追加应去重");
        let removed = success(service(&f, "playlists/tracks/remove", json!({"userId":1,"id":id,"trackIds":["tr-fa-song-1"]}))).await?;
        ensure!(removed["removed"] == 2, "移除应删除全部重复位置");
        let items = json!([
            {"kind":"track","trackId":"tr-fa-song-1"},
            {"kind":"album","album":{"platform":"fa","id":"album-1","name":"测试专辑","artist":"测试歌手"}},
            {"kind":"artist","artist":{"platform":"fa","id":"artist-1","name":"测试歌手"}}
        ]);
        success(service(&f, "stars/set", json!({"userId":1,"starred":true,"items":items}))).await?;
        let stars = success(service(&f, "stars/list", json!({"userId":1}))).await?;
        ensure!(stars["items"].as_array().unwrap().len() == 3, "三类收藏必须分别存储");
        success(service(&f, "ratings/set", json!({"userId":1,"trackId":"tr-fa-song-2","rating":5}))).await?;
        let ratings = success(service(&f, "ratings/list", json!({"userId":1}))).await?;
        ensure!(ratings["items"] == json!([{"trackId":"tr-fa-song-2","rating":5}]), "评分结果错误");
        let queue = json!({"trackIds":["tr-fa-song-2","tr-fa-song-3"],"currentId":"tr-fa-song-2","positionMs":1200,"changedAt":-1,"changedBy":"服务测试播放器"});
        success(service(&f, "queue/put", json!({"userId":1,"queue":queue}))).await?;
        let saved = success(service(&f, "queue/get", json!({"userId":1}))).await?;
        ensure!(saved["queue"]["trackIds"] == queue["trackIds"] && saved["queue"]["changedAt"].as_i64().unwrap() > 0, "队列时间必须由宿主生成");
        success(service(&f, "playback/report", json!({"userId":1,"trackId":"tr-fa-song-2","event":"started","client":"服务测试播放器"}))).await?;
        let playing = success(service(&f, "playback/now-playing", json!({}))).await?;
        ensure!(playing["items"][0]["trackId"] == "tr-fa-song-2" && playing["items"][0]["userName"] == "admin", "正在播放输出错误");
        let started_at = now_ms() - 120000;
        let played = json!({"userId":1,"trackId":"tr-fa-song-2","event":"played","client":"服务测试播放器","sessionKey":"host-session","playedAt":started_at,"durationMs":120000});
        success(service(&f, "playback/report", played.clone())).await?;
        success(service(&f, "playback/report", played)).await?;
        for capability in ["history/recent", "history/frequent"] {
            let history = success(service(&f, capability, json!({"userId":1,"limit":10}))).await?;
            ensure!(history["ids"] == json!(["tr-fa-song-2"]), "历史 IDs 错误");
        }
        let cookie = login(&f, "admin", PASSWORD).await?;
        let stats = success(web(&f, &cookie, Method::GET, "/stats?range=all")).await?;
        ensure!(stats["plays"] == 1 && stats["clientMs"] == 120000 && stats["webMs"] == 0 && no_extra(&stats), "服务上报没有按 client 防重落统计");
        let history = success(web(&f, &cookie, Method::GET, "/stats/history?page=1&limit=1")).await?;
        ensure!(history["total"] == 1 && no_extra(&history), "上报重复写入了历史或泄漏 extra");
        let current = success(service(&f, "playlists/get", json!({"userId":1,"id":id}))).await?;
        failure(service(&f, "playlists/tracks/replace", json!({"userId":1,"id":id,"trackIds":["tr-fa-song-4","tr-fa-missing"]})), StatusCode::NOT_FOUND, "not_found").await?;
        let after = success(service(&f, "playlists/get", json!({"userId":1,"id":id}))).await?;
        ensure!(current == after, "缺失曲目不能部分替换歌单");
        success(service(&f, "playlists/delete", json!({"userId":1,"id":id}))).await?;
        failure(service(&f, "playlists/get", json!({"userId":1,"id":id})), StatusCode::NOT_FOUND, "not_found").await?;
        Ok(())
    }.await;
    let shutdown = f.host.shutdown().await;
    result?;
    shutdown?;
    Ok(())
}

#[tokio::test]
async fn 网页歌单权限分页历史封面与订阅导入共享宿主服务() -> Result<()> {
    let f = start().await?;
    let result: Result<()> = async {
        prepare(&f).await?;
        let admin = login(&f, "admin", PASSWORD).await?;
        for name in ["甲用户", "乙用户"] {
            success(web(&f, &admin, Method::POST, "/users").json(&json!({"name":name,"password":"网页测试口令123","isAdmin":false}))).await?;
        }
        let owner = login(&f, "甲用户", "网页测试口令123").await?;
        let other = login(&f, "乙用户", "网页测试口令123").await?;
        let playlist = success(web(&f, &owner, Method::POST, "/library/playlists").json(&json!({"name":"网页私有歌单","public":false,"trackIds":["tr-fa-song-1","tr-fa-song-2"]}))).await?;
        let id = playlist_id(&playlist)?;
        ensure!(playlist["playlist"]["ownerId"] == 2, "网页身份没有来自 Cookie");
        failure(web(&f, &owner, Method::POST, "/library/playlists").json(&json!({"userId":1,"name":"冒充管理员"})), StatusCode::BAD_REQUEST, "bad_request").await?;
        failure(web(&f, &other, Method::GET, &format!("/library/playlists/{id}")), StatusCode::FORBIDDEN, "forbidden").await?;
        failure(web(&f, &other, Method::PATCH, &format!("/library/playlists/{id}")).json(&json!({"name":"越权"})), StatusCode::FORBIDDEN, "forbidden").await?;
        success(web(&f, &admin, Method::GET, &format!("/library/playlists/{id}"))).await?;
        let first = success(web(&f, &owner, Method::GET, &format!("/library/playlists/{id}/tracks?page=1&limit=1"))).await?;
        ensure!(first["total"] == 2 && first["hasMore"] == true && no_extra(&first), "曲目分页或 extra 剥离错误");
        let empty = success(web(&f, &owner, Method::GET, &format!("/library/playlists/{id}/tracks?page=3&limit=1"))).await?;
        ensure!(empty["items"] == json!([]) && empty["hasMore"] == false && empty["total"] == 2, "末页分页错误");
        let replaced = success(web(&f, &owner, Method::PUT, &format!("/library/playlists/{id}/tracks")).json(&json!({"trackIds":["tr-fa-song-2","tr-fa-song-3"],"expectedRevision":playlist["playlist"]["revision"]}))).await?;
        failure(web(&f, &owner, Method::PUT, &format!("/library/playlists/{id}/tracks")).json(&json!({"trackIds":[],"expectedRevision":playlist["playlist"]["revision"]})), StatusCode::CONFLICT, "conflict").await?;
        let history = success(web(&f, &owner, Method::GET, &format!("/library/playlists/{id}/history"))).await?;
        ensure!(history["total"] == 1, "歌单变更前历史未保存");
        let history_id = history["items"][0]["id"].as_i64().context("历史没有 ID")?;
        success(web(&f, &owner, Method::POST, &format!("/library/playlists/{id}/history/{history_id}/restore")).json(&json!({"expectedRevision":replaced["playlist"]["revision"]}))).await?;
        let mut picture = image_bytes(ImageFormat::Png)?;
        picture.resize(3 * 1024 * 1024, 0);
        let cover = success(web(&f, &owner, Method::POST, "/library/playlists/cover").json(&json!({"contentType":"image/png","dataB64":STANDARD.encode(&picture)}))).await?;
        let updated = success(web(&f, &owner, Method::PATCH, &format!("/library/playlists/{id}")).json(&json!({"coverId":cover["coverId"],"public":true}))).await?;
        ensure!(updated["playlist"]["revision"] == playlist["playlist"]["revision"], "封面关联不能改变曲目摘要");
        let response = f.client.get(format!("{}/web/api/cover", f.root)).header("cookie", &owner).query(&[("target", json!({"coverId":cover["coverId"]}).to_string()), ("size", "2".into())]).send().await?;
        ensure!(response.status() == StatusCode::OK && response.headers()["content-type"] == "image/png", "H7 没有交付刚上传的封面");
        let decoded = image::load_from_memory(&response.bytes().await?)?;
        ensure!(decoded.width() == 2, "H7 没有处理尺寸");
        success(web(&f, &other, Method::GET, &format!("/library/playlists/{id}"))).await?;
        failure(web(&f, &other, Method::DELETE, &format!("/library/playlists/{id}")), StatusCode::FORBIDDEN, "forbidden").await?;
        let remote = success(web(&f, &owner, Method::POST, "/library/import").json(&json!({"platform":"fa","input":"list-1","name":"在线导入","public":false}))).await?;
        ensure!(remote["added"] == 3 && remote["playlists"][0]["durationMs"] == 360000, "在线导入没有抓全分页");
        let imported = remote["playlists"][0]["id"].as_str().context("导入没有 ID")?;
        let configured = success(web(&f, &owner, Method::PUT, &format!("/library/playlists/{imported}/subscription")).json(&json!({"platform":"fa","input":"list-2","auto":true}))).await?;
        ensure!(configured["subscription"]["nextAt"].as_i64().unwrap() > now_ms(), "订阅没有保存 nextAt");
        let synced = success(web(&f, &owner, Method::POST, &format!("/library/playlists/{imported}/subscription/sync")).json(&json!({"expectedVersion":configured["subscription"]["version"]}))).await?;
        ensure!(synced["added"] == 2 && synced["playlist"]["trackCount"] == 5, "手动同步没有追加新曲目");
        let again = success(web(&f, &owner, Method::POST, &format!("/library/playlists/{imported}/subscription/sync")).json(&json!({}))).await?;
        ensure!(again["added"] == 0, "订阅重复加入已见曲目");
        success(web(&f, &owner, Method::DELETE, &format!("/library/playlists/{imported}/subscription"))).await?;
        let cancelled = success(web(&f, &owner, Method::GET, &format!("/library/playlists/{imported}/subscription"))).await?;
        ensure!(cancelled["subscription"].is_null(), "取消订阅后仍有配置");
        success(web(&f, &owner, Method::POST, "/library/import").json(&json!({"text":"tr-fa-song-1\ntr-fa-song-1","targetId":id}))).await?;
        success(web(&f, &owner, Method::POST, "/library/stars").json(&json!({"starred":true,"items":[{"kind":"track","trackId":"tr-fa-song-4"}]}))).await?;
        success(web(&f, &owner, Method::PUT, "/library/ratings").json(&json!({"trackId":"tr-fa-song-4","rating":4}))).await?;
        success(web(&f, &owner, Method::PUT, "/library/queue").json(&json!({"queue":{"trackIds":["tr-fa-song-4"],"currentId":"tr-fa-song-4","positionMs":10,"changedAt":0,"changedBy":"网页"}}))).await?;
        for path in ["/library/stars", "/library/ratings"] {
            ensure!(success(web(&f, &other, Method::GET, path)).await?["total"] == 0, "私有收藏/评分泄漏");
        }
        ensure!(success(web(&f, &other, Method::GET, "/library/queue")).await?["queue"].is_null(), "私有队列泄漏");
        let owner_search = success(web(&f, &owner, Method::GET, "/library/search?query=离线&page=1&limit=1")).await?;
        let other_search = success(web(&f, &other, Method::GET, "/library/search?query=离线&page=1&limit=1")).await?;
        ensure!(owner_search["total"] == 5 && other_search["total"] == 2 && no_extra(&owner_search) && no_extra(&other_search), "网页搜索必须在可读集合中计算 total");
        let contains = success(web(&f, &other, Method::POST, "/library/contains").json(&json!({"trackIds":["tr-fa-song-1","tr-fa-song-4"]}))).await?;
        ensure!(contains["ids"] == json!(["tr-fa-song-1"]), "contains 越过私有边界");
        Ok(())
    }.await;
    let shutdown = f.host.shutdown().await;
    result?;
    shutdown?;
    Ok(())
}

#[tokio::test]
async fn 异常在线分页整批拒绝且网页上报校验_cookie_csrf_与进度幂等() -> Result<()> {
    let f = start().await?;
    let result: Result<()> = async {
        let admin = login(&f, "admin", PASSWORD).await?;
        for (input, code) in [("repeat", "upstream"), ("changed", "upstream"), ("incomplete", "upstream"), ("empty-page", "upstream"), ("over-limit", "limit_exceeded"), ("empty", "bad_request")] {
            let status = if code == "upstream" { StatusCode::BAD_GATEWAY } else if code == "limit_exceeded" { StatusCode::UNPROCESSABLE_ENTITY } else { StatusCode::BAD_REQUEST };
            failure(web(&f, &admin, Method::POST, "/library/import").json(&json!({"platform":"fa","input":input})), status, code).await?;
        }
        ensure!(success(web(&f, &admin, Method::GET, "/library/playlists")).await?["total"] == 0, "异常分页部分创建了歌单");
        let db = Db::open(f.directory.path()).await?;
        db.main_read(|tx| {
            ensure!(tx.query_row("SELECT count(*) FROM tracks", [], |row| row.get::<_, i64>(0))? == 0, "失败抓取不应永久落曲目");
            Ok(())
        }).await?;
        let duplicate = success(web(&f, &admin, Method::POST, "/library/import").json(&json!({"platform":"fa","input":"duplicates"}))).await?;
        ensure!(duplicate["added"] == 3, "完整分页内的重复项应去重，而不是重复加入");
        failure(f.client.get(format!("{}/web/api/library/tracks", f.root)), StatusCode::UNAUTHORIZED, "unauthorized").await?;
        failure(f.client.post(format!("{}/web/api/stats/report", f.root)).json(&json!({"trackId":"tr-fa-song-1","event":"played"})), StatusCode::UNAUTHORIZED, "unauthorized").await?;
        failure(web(&f, &admin, Method::POST, "/stats/report").header("origin", "https://evil.invalid").json(&json!({"trackId":"tr-fa-song-1","event":"played"})), StatusCode::FORBIDDEN, "forbidden").await?;
        failure(web(&f, &admin, Method::POST, "/library/playlists").header("sec-fetch-site", "same-site").json(&json!({"name":"跨站"})), StatusCode::FORBIDDEN, "forbidden").await?;
        failure(f.client.post(format!("{}/web/api/library/playlists", f.root)).header("cookie", &admin).header("content-type", "application/x-www-form-urlencoded").body("name=form"), StatusCode::BAD_REQUEST, "bad_request").await?;
        for body in ["null", "{}{}", "{"] {
            failure(web(&f, &admin, Method::POST, "/library/playlists").body(body), StatusCode::BAD_REQUEST, "bad_request").await?;
        }
        for path in ["/library/tracks?page=0", "/library/search?limit=201", "/stats/history?page=x", "/stats/daily?range=custom&from=2025-02-29&to=2025-06-01", "/library/stars?kind=wrong"] {
            failure(web(&f, &admin, Method::GET, path), StatusCode::BAD_REQUEST, "bad_request").await?;
        }
        failure(web(&f, &admin, Method::POST, "/stats/report").json(&json!({"userId":2,"origin":"client","trackId":"tr-fa-song-1","event":"played"})), StatusCode::BAD_REQUEST, "bad_request").await?;
        failure(web(&f, &admin, Method::PUT, "/library/playlists").json(&json!({})), StatusCode::METHOD_NOT_ALLOWED, "bad_request").await?;
        success(web(&f, &admin, Method::POST, "/stats").header("origin", &f.root).header("sec-fetch-site", "same-origin").json(&json!({"trackId":"tr-fa-song-1","event":"started","client":"网页端"}))).await?;
        let start = now_ms() - 600000;
        let (first_day, last_day) = db.main_read(move |tx| Ok(tx.query_row("SELECT strftime('%Y-%m-%d', (?1 / 1000) + 28800, 'unixepoch'),strftime('%Y-%m-%d', (?2 / 1000) + 28800, 'unixepoch')", [start, start + 120000], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?)).await?;
        let day = (start + 8 * 3600000).div_euclid(86400000);
        let first_available = ((day + 1) * 86400000 - 8 * 3600000 - start) as u64;
        let days = |ms: u64| {
            let mut values = serde_json::Map::new();
            values.insert(first_day.clone(), json!(ms.min(first_available)));
            if ms > first_available { values.insert(last_day.clone(), json!(ms - first_available)); }
            Value::Object(values)
        };
        for milliseconds in [60000, 50000, 120000, 120000] {
            success(web(&f, &admin, Method::POST, "/stats/progress").json(&json!({"sessionKey":"web-h5-session","trackId":"tr-fa-song-1","startedAt":start,"days":days(milliseconds)}))).await?;
        }
        success(web(&f, &admin, Method::POST, "/stats/report").json(&json!({"trackId":"tr-fa-song-1","event":"played","sessionKey":"web-h5-session","playedAt":start,"durationMs":120000}))).await?;
        let stats = success(web(&f, &admin, Method::GET, "/stats?range=all")).await?;
        ensure!(stats["webMs"] == 120000 && stats["clientMs"] == 0 && stats["plays"] == 1 && no_extra(&stats), "网页来源或累计幂等错误");
        for (path, total) in [("/stats/daily?range=7d&limit=1", 7), ("/stats/tracks?range=all", 1), ("/stats/artists?range=all", 1), ("/stats/platforms?range=all", 1), ("/stats/now-playing", 1), ("/stats/history", 1)] {
            let page = success(web(&f, &admin, Method::GET, path)).await?;
            ensure!(page["total"] == total && no_extra(&page), "统计分项分页错误：{path}");
        }
        let padded = format!("{}tr-fa-song-1", " ".repeat(3 * 1024 * 1024));
        success(web(&f, &admin, Method::POST, "/library/import").json(&json!({"text":padded}))).await?;
        failure(web(&f, &admin, Method::POST, "/library/playlists").body(format!("{{\"name\":\"{}\"}}", "x".repeat(2 * 1024 * 1024))), StatusCode::PAYLOAD_TOO_LARGE, "limit_exceeded").await?;
        failure(web(&f, &admin, Method::POST, "/library/playlists/cover").body(format!("{{\"dataB64\":\"{}\"}}", "A".repeat(8 * 1024 * 1024))), StatusCode::PAYLOAD_TOO_LARGE, "limit_exceeded").await?;
        Ok(())
    }.await;
    let shutdown = f.host.shutdown().await;
    result?;
    shutdown?;
    Ok(())
}
