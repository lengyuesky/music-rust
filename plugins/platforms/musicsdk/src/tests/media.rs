//! 歌词、封面、逐字解码与 musicInfo 原样传递。
use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};

async fn binary(env: &Environment, kind: &str, data: &str) -> Vec<u8> {
    env.evaluate("fixture-codec.js",r#"
        globalThis.fixtureBinary = (kind, text) => {
            const zlib = require('zlib');
            if (kind === 'kw') {
                const bytes = require('iconv-lite').encode(text,'gb18030');
                const key = Buffer.from('yeelion');
                for (let i=0;i<bytes.length;i++) bytes[i] ^= key[i%key.length];
                return Buffer.concat([Buffer.from('tp=content\r\n\r\n'),zlib.deflateSync(Buffer.from(bytes.toString('base64')))]).toString('base64');
            }
            const bytes = zlib.deflateSync(Buffer.from(text));
            const key = [0x40,0x47,0x61,0x77,0x5e,0x32,0x74,0x47,0x51,0x36,0x31,0x2d,0xce,0xd2,0x6e,0x69];
            for (let i=0;i<bytes.length;i++) bytes[i] ^= key[i%16];
            return Buffer.concat([Buffer.from('krc1'),bytes]).toString('base64');
        };
    "#,CallOptions::default()).await.unwrap();
    let value = env
        .call(
            "fixtureBinary",
            vec![json!(kind), json!(data)],
            CallOptions::default(),
        )
        .await
        .unwrap();
    STANDARD.decode(value.as_str().unwrap()).unwrap()
}
fn media_info(platform: &str) -> Value {
    let mut info = flat(platform);
    info["copyrightId"] = json!("COPYRIGHT123");
    info["lrcUrl"] = json!("http://lyrics.example.test/123.lrc");
    info["mrcUrl"] = Value::Null;
    info
}
async fn seed_lyric(http: &Http, env: &Environment, platform: &str, fallback: bool) {
    match platform {
        "wy" => http.push(Reply::json("/song/lyric/v1",json!({"code":200,"lrc":{"lyric":"[00:01.00]测试正文"},"tlyric":{"lyric":"[00:01.00]翻译"},"romalrc":{"lyric":"[00:01.00]罗马音"}}))),
        "tx" => http.push(Reply::json("fcg_query_lyric_new",json!({"code":0,"lyric":STANDARD.encode("[00:01.00]测试正文"),"trans":STANDARD.encode("[00:01.00]翻译")}))),
        "kw" => http.push(Reply::text("newlyric.kuwo.cn",binary(env,"kw","[ti:测试]\n[00:01.00]<0,250>测<250,250>试\n[00:02.00]正文").await)),
        "kg" => {
            http.push(Reply::json("lyrics.kugou.com/search",json!({"candidates":[{"id":9,"accesskey":"KEY","krctype":0,"contenttype":1}]})));
            http.push(Reply::json("lyrics.kugou.com/download",json!({"fmt":"lrc","content":STANDARD.encode("[00:01.00]测试正文")})));
        }
        "mg" => {
            if fallback {
                let mut song = mg_info_song("123"); song["lrcUrl"] = json!("http://lyrics.example.test/123.lrc");
                http.push(Reply::json("resourceinfo.do",json!({"code":"000000","resource":[song]})));
            }
            http.push(Reply::text("lyrics.example.test", "[00:01.00]测试正文\n[00:02.00]下一行"));
        }
        _ => unreachable!(),
    }
}
fn seed_pic(http: &Http, platform: &str, fallback: bool) {
    match platform {
        "wy" => http.push(track_reply("wy")),
        "tx" => {},
        "kw" => http.push(Reply::text("artistpicserver.kuwo.cn","https://image.example.test/77")),
        "kg" => http.push(Reply::json("get_res_privilege",json!({"error_code":0,"data":[{"info":{"image":"https://image.example.test/{size}","imgsize":[400]}}]}))),
        "mg" => {
            if fallback { http.push(track_reply("mg")); }
            http.push(Reply::json("getSongPic",json!({"returnCode":"000000","largePic":"//image.example.test/77"})));
        }
        _ => unreachable!(),
    }
}
async fn capture(env: &Environment, platform: &str) {
    env.evaluate(
        "capture-info.js",
        format!(
            r#"
        const current = __sdk[{platform:?}];
        for (const method of ['getLyric','getPic']) {{
            const original = current[method];
            current[method] = function(info) {{
                globalThis.lastMusicInfo = JSON.parse(JSON.stringify(info));
                return original.call(this,info);
            }};
        }}
        globalThis.capturedInfo = () => lastMusicInfo;
    "#
        ),
        CallOptions::default(),
    )
    .await
    .unwrap();
}
macro_rules! media {
    ($($name:ident => $platform:literal),+ $(,)?) => { $(
        #[tokio::test] async fn $name() {
            let http = Http::new().await; let env = environment(&http).await; capture(&env,$platform).await;
            let raw = media_info($platform); let track = model::track($platform,&raw).unwrap();
            seed_lyric(&http,&env,$platform,false).await;
            let lyric = operation(&env,$platform).lyric(TrackMediaRequest {track:track.clone()}).await.unwrap();
            assert!(lyric.lyric.contains("测试") || lyric.lyric.contains("正文"));
            assert_eq!(env.call("capturedInfo",vec![],CallOptions::default()).await.unwrap(),raw);
            seed_pic(&http,$platform,false);
            let pic = operation(&env,$platform).pic(TrackMediaRequest {track}).await.unwrap();
            assert!(model::valid_url(&pic.url)); assert_eq!(env.call("capturedInfo",vec![],CallOptions::default()).await.unwrap(),raw);
            if $platform == "mg" { assert_eq!(pic.url,"http://image.example.test/77"); }
            http.drained();
        }
    )+ };
}
media!(网易云真实歌词封面与原样extra => "wy", qq真实歌词封面与原样extra => "tx", 酷我真实逐字歌词封面与原样extra => "kw", 酷狗真实歌词封面与原样extra => "kg", 咪咕真实歌词封面与原样extra => "mg");
#[tokio::test]
async fn 五平台缺失extra仍可拼最小对象取歌词封面() {
    for platform in PLATFORMS {
        let http = Http::new().await;
        let env = environment(&http).await;
        capture(&env, platform).await;
        let mut track = model::track(platform, &media_info(platform)).unwrap();
        track.extra = None;
        let expected = model::music_info(&track).unwrap();
        seed_lyric(&http, &env, platform, true).await;
        operation(&env, platform)
            .lyric(TrackMediaRequest {
                track: track.clone(),
            })
            .await
            .unwrap();
        assert_eq!(
            env.call("capturedInfo", vec![], CallOptions::default())
                .await
                .unwrap(),
            expected
        );
        seed_pic(&http, platform, true);
        operation(&env, platform)
            .pic(TrackMediaRequest { track })
            .await
            .unwrap();
        assert_eq!(
            env.call("capturedInfo", vec![], CallOptions::default())
                .await
                .unwrap(),
            expected
        );
        http.drained();
    }
}
#[tokio::test]
async fn 酷狗真实krc解压逐字翻译罗马音() {
    let http = Http::new().await;
    let env = environment(&http).await;
    let language = STANDARD.encode(json!({"content":[{"type":0,"lyricContent":[["ce","shi"]]},{"type":1,"lyricContent":[["翻译"]]}]}).to_string());
    let text = format!("[language:{language}]\n[1000,500]<0,250,0>测<250,250,0>试");
    let encoded = STANDARD.encode(binary(&env, "kg", &text).await);
    http.push(Reply::json(
        "lyrics.kugou.com/search",
        json!({"candidates":[{"id":9,"accesskey":"KEY","krctype":1,"contenttype":0}]}),
    ));
    http.push(Reply::json(
        "lyrics.kugou.com/download",
        json!({"fmt":"krc","content":encoded}),
    ));
    let lyric = operation(&env, "kg")
        .lyric(TrackMediaRequest {
            track: model::track("kg", &flat("kg")).unwrap(),
        })
        .await
        .unwrap();
    assert!(lyric.lyric.contains("测试"));
    assert!(lyric.lxlyric.unwrap().contains("<0,250>"));
    assert!(lyric.tlyric.unwrap().contains("翻译"));
    assert!(lyric.rlyric.unwrap().contains("ceshi"));
    http.drained();
}
#[tokio::test]
async fn 咪咕真实mrc的六十四位bigint解密与逐字转换() {
    let http = Http::new().await;
    let env = environment(&http).await;
    // 生成与上游 64 位 XXTEA 相反方向的离线样本，生产解密器仍来自实际 bundle。
    env.evaluate("mrc-fixture.js",r#"
        globalThis.encodeMrc = text => {
            const key=[27303562373562475n,18014862372307051n,22799692160172081n,34058940340699235n];
            const L=x=>BigInt.asIntN(64,x), bytes=Buffer.from(text,'utf16le'), n=Math.ceil(bytes.length/8), values=[];
            for(let p=0;p<n;p++) { let v=0n; for(let i=0;i<8;i++) v |= BigInt(bytes[p*8+i]||0)<<BigInt(i*8); values.push(L(v)); }
            const mx=(z,y,sum,p,e)=>L(L(L(z>>5n)^L(y<<2n))+L(L(y>>3n)^L(z<<4n))) ^ L(L(y^sum)+L(z^key[(p&3)^e]));
            let sum=0n,z=values[n-1];
            for(let rounds=6+Math.floor(52/n);rounds>0;rounds--) {
                sum=L(sum+2654435769n); const e=Number((sum>>2n)&3n);
                for(let p=0;p<n-1;p++) { const y=values[p+1]; values[p]=L(values[p]+mx(z,y,sum,p,e)); z=values[p]; }
                const y=values[0]; values[n-1]=L(values[n-1]+mx(z,y,sum,n-1,e)); z=values[n-1];
            }
            return values.map(v=>BigInt.asUintN(64,v).toString(16).padStart(16,'0')).join('');
        };
    "#,CallOptions::default()).await.unwrap();
    let encrypted = env
        .call(
            "encodeMrc",
            vec![json!("[1000,500](1000,250)测(1250,250)试\n")],
            CallOptions::default(),
        )
        .await
        .unwrap();
    http.push(Reply::text(
        "lyrics.example.test",
        encrypted.as_str().unwrap().to_owned(),
    ));
    let mut info = media_info("mg");
    info["mrcUrl"] = json!("http://lyrics.example.test/123.mrc");
    let lyric = operation(&env, "mg")
        .lyric(TrackMediaRequest {
            track: model::track("mg", &info).unwrap(),
        })
        .await
        .unwrap();
    assert!(lyric.lyric.contains("测试"));
    assert!(lyric.lxlyric.unwrap().contains("<0,250>"));
    http.drained();
}
#[tokio::test]
async fn 咪咕纯文本歌词回落保留参考实现假时间标签() {
    let http = Http::new().await;
    let env = environment(&http).await;
    http.push(Reply::text("lyrics.example.test", "第一行\n第二行"));
    let lyric = operation(&env, "mg")
        .lyric(TrackMediaRequest {
            track: model::track("mg", &media_info("mg")).unwrap(),
        })
        .await
        .unwrap();
    assert_eq!(lyric.lyric, "[00:00.00]第一行\n[00:03.00]第二行");
    http.drained();
}
#[tokio::test]
async fn 空歌词与无效封面不会伪造成功() {
    for platform in ["wy", "tx", "kg", "mg"] {
        let http = Http::new().await;
        let env = environment(&http).await;
        match platform {
            "wy" => http.push(Reply::json(
                "/song/lyric/v1",
                json!({"code":200,"lrc":{"lyric":""}}),
            )),
            "tx" => http.push(Reply::json(
                "fcg_query_lyric_new",
                json!({"code":0,"lyric":""}),
            )),
            "kg" => http.push(Reply::json(
                "lyrics.kugou.com/search",
                json!({"candidates":[]}),
            )),
            "mg" => {
                let mut song = mg_info_song("123");
                song["lrcUrl"] = Value::Null;
                http.push(Reply::json(
                    "resourceinfo.do",
                    json!({"code":"000000","resource":[song]}),
                ));
            }
            _ => unreachable!(),
        }
        assert_eq!(
            operation(&env, platform)
                .lyric(TrackMediaRequest {
                    track: model::track(platform, &flat(platform)).unwrap()
                })
                .await
                .unwrap_err()
                .code,
            ErrorCode::NotFound
        );
        http.drained();
    }
    let http = Http::new().await;
    let env = environment(&http).await;
    http.push(Reply::text("artistpicserver.kuwo.cn", "不是封面"));
    assert_eq!(
        operation(&env, "kw")
            .pic(TrackMediaRequest {
                track: model::track("kw", &flat("kw")).unwrap()
            })
            .await
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
}
