#![cfg(target_os = "linux")]
//! 经真实宿主、独立平台进程和独立服务进程验证协议 8.3；所有请求都由服务夹具经 host.sock 发起。

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use lxsc_host::{Host, config::Config, db::Db, plugins::supervisor::PluginState};
use lxsc_proto::{LINUX_AMD64, LINUX_ARM64, Manifest};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::time::{Instant, sleep, timeout};

const PLATFORM: &str = "fixture-catalog-platform";
const SERVICE: &str = "fixture-catalog-service";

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
    fs::create_dir_all(executable.parent().context("测试插件缺少入口目录")?)?;
    fs::copy(binary, &executable)?;
    fs::set_permissions(executable, fs::Permissions::from_mode(0o755))?;
    fs::write(root.join("plugin.json"), serde_json::to_vec(&manifest)?)?;
    Ok(())
}

async fn start(with_example: bool) -> Result<(TempDir, Host, Client, String)> {
    let dir = tempfile::Builder::new()
        .prefix("lxsc-cat-")
        .tempdir_in("/tmp")?;
    stage(
        dir.path(),
        include_str!("../catalog/platform.json"),
        env!("CARGO_BIN_EXE_fixture-catalog-platform"),
    )?;
    stage(
        dir.path(),
        include_str!("../catalog/service.json"),
        env!("CARGO_BIN_EXE_fixture-catalog-service"),
    )?;
    if with_example {
        stage(
            dir.path(),
            include_str!("../platform/plugin.json"),
            env!("CARGO_BIN_EXE_fixture-platform"),
        )?;
    }
    let db = Db::open(dir.path()).await?;
    db.set_setting(
        "searchSources",
        if with_example {
            "[\"fa\",\"fb\",\"fc\",\"fx\"]"
        } else {
            "[\"fa\",\"fb\",\"fc\"]"
        },
    )
    .await?;
    let host = Host::start(Config {
        listen: "127.0.0.1:0".into(),
        data_dir: dir.path().to_owned(),
        admin_password: "catalog-integration-password".into(),
        ..Config::default()
    })
    .await?;
    let ready = timeout(Duration::from_secs(15), async {
        loop {
            if [PLATFORM, SERVICE].iter().all(|id| {
                host.supervisor()
                    .status(id)
                    .is_some_and(|status| status.state == PluginState::Ready)
            }) && (!with_example
                || host
                    .supervisor()
                    .status("fixture-platform")
                    .is_some_and(|status| status.state == PluginState::Ready))
            {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    if ready.is_err() {
        host.shutdown().await?;
        anyhow::bail!("曲库测试插件未就绪");
    }
    let base = format!("http://{}/catalog-test/rest/catalog", host.local_addr());
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()?;
    Ok((dir, host, client, base))
}

async fn success(client: &Client, base: &str, capability: &str, body: Value) -> Result<Value> {
    let response = client
        .post(format!("{base}/{capability}"))
        .json(&body)
        .send()
        .await?;
    let status = response.status();
    let text = response.text().await?;
    ensure!(status.is_success(), "{capability} 返回了 {status}：{text}");
    Ok(serde_json::from_str(&text)?)
}
async fn failure(
    client: &Client,
    base: &str,
    capability: &str,
    body: Value,
    status: StatusCode,
    code: &str,
) -> Result<Value> {
    let response = client
        .post(format!("{base}/{capability}"))
        .json(&body)
        .send()
        .await?;
    let actual = response.status();
    let text = response.text().await?;
    ensure!(
        actual == status,
        "{capability} 状态应为 {status}，实际 {actual}：{text}"
    );
    let value: Value = serde_json::from_str(&text)?;
    ensure!(
        value["error"]["code"] == code,
        "{capability} 错误码不符合契约：{text}"
    );
    Ok(value)
}
fn no_extra(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().all(no_extra),
        Value::Object(object) => !object.contains_key("extra") && object.values().all(no_extra),
        _ => true,
    }
}
fn artist(platform: &str) -> Value {
    json!({"platform":platform,"id":"artist-1","name":"测试歌手","avatar":null,"albumCount":null})
}
fn album(platform: &str) -> Value {
    json!({"platform":platform,"id":"album-1","name":"测试专辑","artist":"测试歌手","artistId":"artist-1","cover":null,"publishTime":null,"trackCount":null})
}
async fn counters(client: &Client, base: &str, nonce: &str) -> Result<BTreeMap<String, u64>> {
    let result=success(client,base,"artist",json!({"artist":{"platform":"fa","id":nonce,"name":"调用计数","avatar":null,"albumCount":null}})).await?;
    Ok(serde_json::from_str(
        result["description"]
            .as_str()
            .context("夹具没有返回调用计数")?,
    )?)
}

#[tokio::test]
async fn 真实宿主经服务插件实现全部十五个曲库接口() -> Result<()> {
    let (dir, host, client, base) = start(false).await?;
    let result = async {
        failure(
            &client,
            &base,
            "track",
            json!({"id":"tr-fa-song-1","localOnly":true}),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await?;
        let track = success(&client, &base, "track", json!({"id":"tr-fa-song-1"})).await?;
        ensure!(
            track["track"]["id"] == "tr-fa-song-1" && no_extra(&track),
            "宿主曲目标识或 extra 投影错误"
        );
        let query =
            json!({"query":"测试","platforms":["fa","fb","fc"],"page":1,"limit":2,"stream":false});
        let search = success(&client, &base, "search/tracks", query).await?;
        let ids = search["items"]
            .as_array()
            .context("搜索缺少 items")?
            .iter()
            .map(|track| track["id"].as_str().unwrap())
            .collect::<Vec<_>>();
        ensure!(
            ids == [
                "tr-fa-song-1",
                "tr-fb-song-1",
                "tr-fa-song-2",
                "tr-fb-song-2"
            ] && search["failed"] == json!(["fc"])
                && no_extra(&search),
            "搜索交错合并或部分失败错误：{search}"
        );
        let batch = success(
            &client,
            &base,
            "tracks",
            json!({"ids":["tr-fa-song-2","tr-fa-missing","tr-fa-song-1","tr-fa-song-2"]}),
        )
        .await?;
        ensure!(
            batch["items"].as_array().unwrap().len() == 3
                && batch["items"][0]["id"] == "tr-fa-song-2"
                && batch["items"][2]["id"] == "tr-fa-song-2"
                && no_extra(&batch),
            "批量读取不保序或没有跳过缺失"
        );
        for (kind, query, expected) in [("artists", "测试歌手", 1usize), ("albums", "测试专辑", 2)]
        {
            let result = success(
                &client,
                &base,
                &format!("search/{kind}"),
                json!({"query":query,"platforms":["fa","fb","fc"],"page":1,"limit":20}),
            )
            .await?;
            ensure!(
                result["items"].as_array().unwrap().len() == expected
                    && result["failed"] == json!(["fc"])
                    && result["hasMore"] == false,
                "元数据搜索或能力回落错误：{result}"
            );
        }
        let detail = success(&client, &base, "artist", json!({"artist":artist("fa")})).await?;
        ensure!(detail["description"] == "测试歌手介绍", "歌手详情错误");
        let albums = success(
            &client,
            &base,
            "artist/albums",
            json!({"artist":artist("fa"),"page":1}),
        )
        .await?;
        ensure!(
            albums["items"].as_array().unwrap().len() == 1,
            "歌手专辑固定页长未生效"
        );
        let songs = success(
            &client,
            &base,
            "artist/tracks",
            json!({"artist":artist("fa"),"limit":10}),
        )
        .await?;
        ensure!(
            songs["items"].as_array().unwrap().len() == 2 && no_extra(&songs),
            "歌手曲目或输出投影错误"
        );
        let album = success(&client, &base, "album", json!({"album":album("fa")})).await?;
        ensure!(
            album["items"].as_array().unwrap().len() == 2 && no_extra(&album),
            "专辑详情错误"
        );
        let boards = success(&client, &base, "boards", json!({"platform":"fa"})).await?;
        ensure!(
            boards["items"].as_array().unwrap().len() == 3
                && boards["items"][0]["id"] == "lb-fa-top-a-b",
            "榜单标识或目录错误"
        );
        let board = success(&client, &base, "board", json!({"id":"lb-fa-top-a-b"})).await?;
        ensure!(
            board["items"].as_array().unwrap().len() == 5
                && board["items"][4]["id"] == "tr-fa-song-5"
                && board["board"]["trackCount"] == 5
                && board["board"]["durationMs"] == 600_000
                && no_extra(&board),
            "榜单没有整榜拼接：{board}"
        );
        let once = success(&client, &base, "board", json!({"id":"lb-fa-once"})).await?;
        ensure!(
            once["items"].as_array().unwrap().len() == 3,
            "pageSize=0 没有一次给全"
        );
        failure(
            &client,
            &base,
            "board",
            json!({"id":"lb-fa-empty"}),
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
        )
        .await?;
        let lists = success(
            &client,
            &base,
            "songlists",
            json!({"platform":"fa","page":1,"sortId":null,"tagId":null}),
        )
        .await?;
        ensure!(lists["items"][0]["id"] == "list-1", "歌单广场错误");
        let list = success(
            &client,
            &base,
            "songlist",
            json!({"platform":"fa","id":"list-1","page":1}),
        )
        .await?;
        ensure!(
            list["info"]["name"] == "测试在线歌单"
                && list["pageSize"] == 2
                && list["hasMore"] == true
                && no_extra(&list),
            "在线歌单第一页错误"
        );
        let list_next = success(
            &client,
            &base,
            "songlist",
            json!({"platform":"fa","id":"list-1","page":2}),
        )
        .await?;
        ensure!(
            list_next["items"][0]["id"] == "tr-fa-song-3" && list_next["hasMore"] == false,
            "在线歌单下一页错误"
        );
        failure(
            &client,
            &base,
            "lyric",
            json!({"trackId":"tr-fa-song-1","cachedOnly":true}),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await?;
        let lyric = success(&client, &base, "lyric", json!({"trackId":"tr-fa-song-1"})).await?;
        ensure!(
            lyric["lyric"] == "[00:01.00]测试歌词" && lyric["tlyric"] == "[00:01.00]翻译",
            "平台没有收到完整曲目/歌词形状错误"
        );
        ensure!(
            success(
                &client,
                &base,
                "lyric",
                json!({"trackId":"tr-fa-song-1","cachedOnly":true})
            )
            .await?
                == lyric,
            "cachedOnly 没有命中成功缓存"
        );
        let found = success(
            &client,
            &base,
            "lyric/find",
            json!({"artist":"测试歌手","title":"测试歌曲"}),
        )
        .await?;
        ensure!(
            found["track"]["name"] == "测试歌曲" && found["lyrics"] == lyric && no_extra(&found),
            "传统歌词按名定位错误"
        );
        let counts = counters(&client, &base, "counter-1").await?;
        ensure!(
            !counts.contains_key("fb/search/artists")
                && !counts.contains_key("fb/search/albums")
                && !counts.contains_key("fb/artist"),
            "调用了未声明的能力"
        );
        ensure!(counts.get("fa/lyric") == Some(&1), "歌词缓存反复请求平台");
        let db = Db::open(dir.path()).await?;
        let persisted = db.search_tracks("测试歌曲", 20, 0).await?;
        ensure!(
            persisted.items.len() == 5 && persisted.items.iter().all(|track| track.extra.is_some()),
            "完整榜单快照和元数据未同事务落库"
        );
        let response = client
            .get(format!(
                "http://{}/web/api/catalog/platforms",
                host.local_addr()
            ))
            .send()
            .await?;
        ensure!(
            response.status() == StatusCode::UNAUTHORIZED,
            "网页接口未使用统一登录提取器"
        );
        Ok(())
    }
    .await;
    host.shutdown().await?;
    result
}

#[tokio::test]
async fn 真实示例平台与可控平台逐个完成时流式输出() -> Result<()> {
    let (_dir, host, client, base) = start(true).await?;
    let result=async {
        host.supervisor().set_settings(PLATFORM,serde_json::from_value(json!({"failureMode":"fc","errorCode":"rate_limited","faDelayMs":1000,"fbDelayMs":20,"fcDelayMs":100}))?).await?;
        let started=Instant::now();
        let mut response=client.post(format!("{base}/search/tracks")).json(&json!({"query":"流式隔离查询","platforms":["fa","fb","fc","fx"],"page":1,"limit":2,"stream":true})).send().await?;
        ensure!(response.status()==StatusCode::OK&&response.headers()[reqwest::header::CONTENT_TYPE]=="application/x-ndjson","流式响应头错误");
        let mut body=Vec::new();
        loop {
            body.extend_from_slice(&response.chunk().await?.context("流式搜索提前结束")?);
            if body.contains(&b'\n') { break; }
        }
        let first_end=body.iter().position(|byte|*byte==b'\n').unwrap();
        let first:Value=serde_json::from_slice(&body[..first_end])?;
        ensure!(first["platform"]!="fa"&&started.elapsed()<Duration::from_millis(900),"慢平台阻塞了首行：{first}");
        body.extend_from_slice(&response.bytes().await?);
        let text=String::from_utf8(body)?;
        let lines=text.lines().map(serde_json::from_str::<Value>).collect::<serde_json::Result<Vec<_>>>()?;
        ensure!(lines.len()==4&&lines.last().unwrap()["platform"]=="fa"&&lines.iter().all(no_extra),"未按完成顺序输出四个平台：{text}");
        let failed=lines.iter().find(|line|line["platform"]=="fc").unwrap();
        ensure!(failed["items"]==json!([])&&failed["error"]["code"]=="rate_limited"&&failed["error"]["retryAfterMs"]==1000,"失败行不符合协议：{failed}");
        let set=lines.iter().map(|line|line["platform"].as_str().unwrap()).collect::<BTreeSet<_>>();
        ensure!(set==BTreeSet::from(["fa","fb","fc","fx"]),"流式重复或遗漏平台");
        let cached=success(&client,&base,"track",json!({"id":"tr-fx-sample","localOnly":true})).await?;
        ensure!(cached["track"]["name"]=="流式隔离查询","示例平台结果没有进入一小时窗口");
        let response=client.post(format!("{base}/search/artists")).json(&json!({"query":"测试歌手","platforms":["fa","fb"],"page":1,"limit":20,"stream":true})).send().await?;
        let lines=response.text().await?.lines().map(serde_json::from_str::<Value>).collect::<serde_json::Result<Vec<_>>>()?;
        ensure!(lines.len()==2&&lines.iter().all(|line|line["items"].as_array().unwrap().len()==1&&line["error"].is_null()),"歌手流式扩展或曲目回落失败");
        Ok(())
    }.await;
    host.shutdown().await?;
    result
}

#[tokio::test]
async fn 真实平台失败缓存与超时例外和全部失败错误() -> Result<()> {
    let (_dir, host, client, base) = start(false).await?;
    let result = async {
        host.supervisor()
            .set_settings(
                PLATFORM,
                serde_json::from_value(json!({"failureMode":"fc","errorCode":"rate_limited"}))?,
            )
            .await?;
        let request = json!({"query":"重复限频","platforms":["fc"],"page":1,"limit":2});
        for _ in 0..2 {
            failure(
                &client,
                &base,
                "search/tracks",
                request.clone(),
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
            )
            .await?;
        }
        let counts = counters(&client, &base, "counter-before").await?;
        ensure!(
            counts.get("fc/search/tracks") == Some(&1),
            "三十秒失败缓存没有合并重复调用"
        );
        host.supervisor()
            .set_settings(
                PLATFORM,
                serde_json::from_value(json!({"failureMode":"fc","errorCode":"timeout"}))?,
            )
            .await?;
        let request = json!({"query":"超时重试","platforms":["fc"],"page":1,"limit":2});
        for _ in 0..2 {
            failure(
                &client,
                &base,
                "search/tracks",
                request.clone(),
                StatusCode::GATEWAY_TIMEOUT,
                "timeout",
            )
            .await?;
        }
        ensure!(
            counters(&client, &base, "counter-after")
                .await?
                .get("fc/search/tracks")
                == Some(&3),
            "超时被错误地缓存"
        );
        host.supervisor()
            .set_settings(
                PLATFORM,
                serde_json::from_value(json!({"failureMode":"all","errorCode":"upstream"}))?,
            )
            .await?;
        failure(
            &client,
            &base,
            "search/tracks",
            json!({"query":"全部失败","platforms":["fa","fb","fc"],"page":1,"limit":2}),
            StatusCode::BAD_GATEWAY,
            "upstream",
        )
        .await?;
        failure(
            &client,
            &base,
            "track",
            json!({"id":"tr-fa-unknown","localOnly":true}),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await?;
        failure(
            &client,
            &base,
            "search/tracks",
            json!({"query":"错误页码","platforms":["fa"],"page":0,"limit":2}),
            StatusCode::BAD_REQUEST,
            "bad_request",
        )
        .await?;
        Ok(())
    }
    .await;
    host.shutdown().await?;
    result
}

#[tokio::test]
async fn 真实榜单重复分页不部分落库并可重新完整加载() -> Result<()> {
    let (dir, host, client, base) = start(false).await?;
    let result = async {
        host.supervisor()
            .set_settings(
                PLATFORM,
                serde_json::from_value(json!({"failureMode":"none","repeatBoardPage":true}))?,
            )
            .await?;
        failure(
            &client,
            &base,
            "board",
            json!({"id":"lb-fa-top-a-b"}),
            StatusCode::BAD_GATEWAY,
            "upstream",
        )
        .await?;
        let db = Db::open(dir.path()).await?;
        ensure!(
            db.search_tracks("", 100, 0).await?.items.is_empty(),
            "不完整榜单发生部分落库"
        );
        host.supervisor()
            .set_settings(
                PLATFORM,
                serde_json::from_value(json!({"failureMode":"none","repeatBoardPage":false}))?,
            )
            .await?;
        let result = success(&client, &base, "board", json!({"id":"lb-fa-top-a-b"})).await?;
        ensure!(
            result["items"].as_array().unwrap().len() == 5,
            "失败重试混用了旧分页"
        );
        Ok(())
    }
    .await;
    host.shutdown().await?;
    result
}
