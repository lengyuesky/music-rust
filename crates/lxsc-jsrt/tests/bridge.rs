use std::{io::Write as _, sync::Arc, time::Duration};

use axum::{
    Router,
    extract::Request as AxumRequest,
    http::{HeaderValue, StatusCode},
    response::Response,
    routing::{any, get},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use lxsc_jsrt::{
    CallGate, CallOptions, Callbacks, Environment, GateConfig, JsError, RuntimeOptions,
};
use lxsc_plugin_sdk::{OutboundClient, proto::NetworkConfig};
use rand::{SeedableRng, rngs::StdRng};
use rsa::{
    BigUint, Oaep, Pkcs1v15Encrypt, RsaPrivateKey, RsaPublicKey,
    pkcs1::EncodeRsaPublicKey,
    pkcs8::{EncodePublicKey, LineEnding},
};
use serde_json::{Value, json};
use tokio::{net::TcpListener, task::JoinHandle};

const PRELUDE: &str = include_str!("../../../plugins/sources/lx/assets/prelude.js");

fn runtime_options() -> RuntimeOptions {
    RuntimeOptions {
        gate: CallGate::new(GateConfig {
            max_running: 8,
            max_queued: 32,
        })
        .unwrap(),
        ..RuntimeOptions::default()
    }
}

async fn environment(network: NetworkConfig, runtime: RuntimeOptions) -> Environment {
    let env = Environment::new(
        OutboundClient::new(&network).unwrap(),
        runtime,
        Callbacks::default(),
    )
    .await
    .unwrap();
    env.evaluate("prelude.js", PRELUDE, CallOptions::default())
        .await
        .unwrap();
    env
}

async fn normal() -> Environment {
    environment(
        NetworkConfig {
            allow_private: true,
            ..NetworkConfig::default()
        },
        runtime_options(),
    )
    .await
}

async fn expression(env: &Environment, expression: &str) -> Result<Value, JsError> {
    env.evaluate(
        "probe.js",
        format!("globalThis.__probe = () => ({expression}\n)"),
        CallOptions::default(),
    )
    .await?;
    env.call(
        "__probe",
        vec![],
        CallOptions::with_timeout(Duration::from_secs(3)),
    )
    .await
}

#[tokio::test]
async fn 四种摘要和hmac均符合公开已知答案且尊重buffer视图() {
    let env = normal().await;
    let hashes = [
        ("MD-5", "900150983cd24fb0d6963f7d28e17f72"),
        ("SHA-1", "a9993e364706816aba3e25717850c26c9cd0d89d"),
        (
            "sha256",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        ),
        (
            "sha512",
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f",
        ),
    ];
    for (alg, expected) in hashes {
        let value = expression(
            &env,
            &format!(
                "__host.hash({alg:?}, Buffer.from([0,97,98,99,0]).subarray(1,4)).toString('hex')"
            ),
        )
        .await
        .unwrap();
        assert_eq!(value, expected);
    }
    let hmacs = [
        ("md5", 16, "9294727a3638bb1c13f48ef8158bfc9d"),
        ("sha1", 20, "b617318655057264e28bc0b6fb378c8ef146be00"),
        (
            "sha256",
            20,
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7",
        ),
        (
            "sha512",
            20,
            "87aa7cdea5ef619d4ff0b4241a1d6cb02379f4e2ce4ec2787ad0b30545e17cde daa833b7d6b8a702038b274eaea3f4e4be9d914eeb61f1702e696c203a126854",
        ),
    ];
    for (alg, n, expected) in hmacs {
        assert_eq!(expression(&env, &format!("__host.hmac({alg:?}, Buffer.alloc({n}, 11), Buffer.from('Hi There')).toString('hex')")).await.unwrap(), expected.replace(' ', ""));
    }
    assert_eq!(expression(&env, "(() => { try { __host.hash('unknown', Buffer.alloc(0)); } catch(e) { return e.name; } })()").await.unwrap(), "TypeError");
    assert_eq!(
        expression(
            &env,
            "require('crypto').createHash('md5').update('a').update('bc').digest('hex')"
        )
        .await
        .unwrap(),
        hashes[0].1
    );
    env.close().await.unwrap();
}

#[tokio::test]
async fn aes所有密钥长度与五种模式符合nist向量() {
    let env = normal().await;
    let keys = [
        (
            128,
            "2b7e151628aed2a6abf7158809cf4f3c",
            [
                "3ad77bb40d7a3660a89ecaf32466ef97",
                "7649abac8119b246cee98e9b12e9197d",
                "874d6191b620e3261bef6864990db6ce",
                "3b3fd92eb72dad20333449f8e83cfb4a",
                "3b3fd92eb72dad20333449f8e83cfb4a",
            ],
        ),
        (
            192,
            "8e73b0f7da0e6452c810f32b809079e562f8ead2522c6b7b",
            [
                "bd334f1d6e45f25ff712a214571fa5cc",
                "4f021db243bc633d7178183a9fa071e8",
                "1abc932417521ca24f2b0459fe7e6e0b",
                "cdc80d6fddf18cab34c25909c99a4174",
                "cdc80d6fddf18cab34c25909c99a4174",
            ],
        ),
        (
            256,
            "603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4",
            [
                "f3eed1bdb5d2a03c064b5a7e3db181f8",
                "f58c4c04d6e5f1ba779eabfb5f7bfbd6",
                "601ec313775789a5b7a7f504bbf3d228",
                "dc7e84bfda79164b7ecd8486985d3860",
                "dc7e84bfda79164b7ecd8486985d3860",
            ],
        ),
    ];
    for (bits, key, values) in keys {
        for (index, mode) in ["ecb", "cbc", "ctr", "cfb", "ofb"].iter().enumerate() {
            let iv = if *mode == "ctr" {
                "f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff"
            } else {
                "000102030405060708090a0b0c0d0e0f"
            };
            let value = expression(&env, &format!(r#"(() => {{
                const key = Buffer.from('{key}', 'hex'), iv = Buffer.from('{iv}', 'hex');
                const plain = Buffer.from('6bc1bee22e409f96e93d7e117393172a', 'hex');
                const data = __host.aes('encrypt', 'aes-{bits}-{mode}', key, iv, plain, false);
                return [data.toString('hex'), __host.aes('decrypt', 'aes-{bits}-{mode}', key, iv, data, false).toString('hex')];
            }})()"#)).await.unwrap();
            assert_eq!(
                value,
                json!([values[index], "6bc1bee22e409f96e93d7e117393172a"]),
                "{bits}/{mode}"
            );
        }
    }
    let padded = expression(&env, "(() => { const key = Buffer.alloc(16), iv = Buffer.alloc(16); const a = __host.aes('encrypt', 'aes-128-cbc', key, iv, Buffer.alloc(0)); return [a.toString('hex'), __host.aes('decrypt','aes-128-cbc',key,iv,a).length]; })()").await.unwrap();
    assert_eq!(padded, json!(["0143db63ee66b0cdff9f69917680151e", 0]));
    assert!(
        expression(
            &env,
            "__host.aes('encrypt','aes-128-ecb',Buffer.alloc(16),null,Buffer.from('x'),false)"
        )
        .await
        .is_err()
    );
    assert!(
        expression(
            &env,
            "__host.aes('encrypt','aes-128-gcm',Buffer.alloc(16),Buffer.alloc(16),Buffer.from('x'))"
        )
        .await
        .is_err()
    );
    env.close().await.unwrap();
}

#[tokio::test]
async fn rsa三种填充和两种pem格式均能工作() {
    let env = normal().await;
    let classic = RsaPublicKey::new(BigUint::from(3233u32), BigUint::from(17u32)).unwrap();
    let pem = classic.to_public_key_pem(LineEnding::LF).unwrap();
    assert_eq!(
        expression(
            &env,
            &format!(
                "__host.rsaPublicEncrypt({},Buffer.from([65]),3).toString('hex')",
                serde_json::to_string(&pem).unwrap()
            )
        )
        .await
        .unwrap(),
        "0ae6"
    );
    let private = RsaPrivateKey::new(&mut StdRng::seed_from_u64(42), 1024).unwrap();
    let public = private.to_public_key();
    let spki = public.to_public_key_pem(LineEnding::LF).unwrap();
    let pkcs1 = public.to_pkcs1_pem(LineEnding::LF).unwrap();
    for pem in [&spki, &pkcs1] {
        for padding in [1, 4, 99] {
            let value = expression(&env, &format!("__host.rsaPublicEncrypt({},Buffer.from('known answer'),{padding}).toString('base64')", serde_json::to_string(pem).unwrap())).await.unwrap();
            let bytes = STANDARD.decode(value.as_str().unwrap()).unwrap();
            let plaintext = if padding == 4 {
                private.decrypt(Oaep::new::<sha1::Sha1>(), &bytes)
            } else {
                private.decrypt(Pkcs1v15Encrypt, &bytes)
            }
            .unwrap();
            assert_eq!(plaintext, b"known answer");
        }
    }
    assert!(
        expression(
            &env,
            "__host.rsaPublicEncrypt('not a key',Buffer.alloc(0),3)"
        )
        .await
        .is_err()
    );
    env.close().await.unwrap();
}

#[tokio::test]
async fn zlib七种操作已知答案与解压大小限制() {
    let env = normal().await;
    for (op, data) in [
        ("inflate", "789ccb48cdc9c90700062c0215"),
        ("unzip", "789ccb48cdc9c90700062c0215"),
        ("inflateRaw", "cb48cdc9c90700"),
        (
            "gunzip",
            "1f8b0800000000000003cb48cdc9c9070086a6103605000000",
        ),
        (
            "unzip",
            "1f8b0800000000000003cb48cdc9c9070086a6103605000000",
        ),
    ] {
        assert_eq!(
            expression(
                &env,
                &format!("__host.zlib('{op}',Buffer.from('{data}','hex')).toString()")
            )
            .await
            .unwrap(),
            "hello"
        );
    }
    for (compress, decompress) in [
        ("deflate", "inflate"),
        ("deflateRaw", "inflateRaw"),
        ("gzip", "gunzip"),
    ] {
        assert_eq!(expression(&env, &format!("__host.zlib('{decompress}',__host.zlib('{compress}',Buffer.from('中文压缩'))).toString()")).await.unwrap(), "中文压缩");
    }
    assert_eq!(expression(&env, "new Promise((resolve,reject) => require('zlib').inflate(Buffer.from('789ccb48cdc9c90700062c0215','hex'),(e,b) => e ? reject(e) : resolve(b.toString())))").await.unwrap(), "hello");
    assert!(
        expression(&env, "__host.zlib('unknown',Buffer.alloc(0))")
            .await
            .is_err()
    );
    assert!(
        expression(&env, "__host.zlib('inflate',Buffer.from('not compressed'))")
            .await
            .is_err()
    );
    env.close().await.unwrap();
    let env = environment(
        NetworkConfig {
            allow_private: true,
            ..NetworkConfig::default()
        },
        RuntimeOptions {
            max_body_bytes: 4096,
            ..runtime_options()
        },
    )
    .await;
    let mut compressed =
        flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    compressed.write_all(&vec![0; 8192]).unwrap();
    let compressed = STANDARD.encode(compressed.finish().unwrap());
    assert!(
        expression(
            &env,
            &format!("__host.zlib('inflate',Buffer.from('{compressed}','base64'))")
        )
        .await
        .unwrap_err()
        .to_string()
        .contains("超过大小限制")
    );
    env.close().await.unwrap();
}

#[tokio::test]
async fn iconv全部编码别名与gb18030四字节字符() {
    let env = normal().await;
    let cases = [
        ("gbk", "中文", "d6d0cec4"),
        ("cp936", "中文", "d6d0cec4"),
        ("gb2312", "中文", "d6d0cec4"),
        ("gb18030", "中文", "d6d0cec4"),
        ("big5", "中文", "a4a4a4e5"),
        ("latin1", "A£ÿ", "41a3ff"),
        ("iso-8859-1", "A£ÿ", "41a3ff"),
        ("binary", "A£ÿ", "41a3ff"),
        ("utf16le", "中", "2d4e"),
        ("utf-16le", "中", "2d4e"),
        ("utf_16le", "中", "2d4e"),
        ("ucs2", "中", "2d4e"),
        ("ucs-2", "中", "2d4e"),
        ("utf16be", "中", "4e2d"),
        ("utf-16be", "中", "4e2d"),
        ("utf8", "中", "e4b8ad"),
        ("unknown", "中", "e4b8ad"),
        ("gb18030", "😀", "9439fc36"),
    ];
    for (enc, text, expected) in cases {
        let result = expression(&env, &format!("(() => {{ const bytes = __host.iconv('encode',{enc:?},{text:?}); return [bytes.toString('hex'),__host.iconv('decode',{enc:?},bytes)]; }})()")).await.unwrap();
        assert_eq!(result, json!([expected, text]), "{enc}");
    }
    assert!(
        expression(&env, "__host.iconv('encode','gbk','😀')")
            .await
            .is_err()
    );
    assert_eq!(
        expression(
            &env,
            "new TextDecoder('gbk').decode(Buffer.from('d6d0cec4','hex'))"
        )
        .await
        .unwrap(),
        "中文"
    );
    assert_eq!(
        expression(
            &env,
            "require('iconv-lite').decode(require('iconv-lite').encode('中文','gbk'),'gbk')"
        )
        .await
        .unwrap(),
        "中文"
    );
    env.close().await.unwrap();
}

#[tokio::test]
async fn random_bytes返回真正buffer且验证边界() {
    let env = normal().await;
    assert_eq!(expression(&env, "(() => { const a = __host.randomBytes(64), b = __host.randomBytes(64); return [Buffer.isBuffer(a),a.length,a.equals(b),__host.randomBytes(0).length,__host.randomBytes(1<<20).length]; })()").await.unwrap(), json!([true,64,false,0,1048576]));
    assert_eq!(
        expression(
            &env,
            "(() => { try { __host.randomBytes(-1); } catch(e) { return e.name } })()"
        )
        .await
        .unwrap(),
        "TypeError"
    );
    assert!(
        expression(&env, "__host.randomBytes((1<<20)+1)")
            .await
            .is_err()
    );
    env.close().await.unwrap();
}

struct Server {
    url: String,
    task: JoinHandle<()>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn server(app: Router) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Server { url, task }
}

async fn fetch(env: &Environment, url: &str, options: &str) -> Value {
    expression(env, &format!(r#"new Promise(resolve => {{
        const options = Object.assign({{url:{url:?}}}, {options});
        const handle = __host.fetch(options, (error, response) => resolve(error
            ? {{error:error.code, response:response}}
            : {{status:response.statusCode, message:response.statusMessage, headers:response.headers,
                body:response.raw.toString(), hex:response.raw.toString('hex'), buffer:Buffer.isBuffer(response.raw)}}));
        if (options.abort) handle.abort();
    }})"#)).await.unwrap()
}

#[tokio::test]
async fn fetch方法请求头正文默认ua和响应回调形状() {
    let local = server(Router::new().route("/echo", any(|request: AxumRequest| async move {
        let method = request.method().to_string(); let path = request.uri().to_string();
        let headers = request.headers().iter().map(|(k,v)| (k.to_string(),Value::String(v.to_str().unwrap_or_default().to_owned()))).collect::<serde_json::Map<String,Value>>();
        let bytes = axum::body::to_bytes(request.into_body(), 65536).await.unwrap();
        let body = json!({"method":method,"path":path,"headers":headers,"body":STANDARD.encode(bytes)}).to_string();
        let mut response = Response::new(axum::body::Body::from(body)); *response.status_mut() = StatusCode::CREATED;
        response.headers_mut().append("set-cookie", HeaderValue::from_static("a=1")); response.headers_mut().append("set-cookie", HeaderValue::from_static("b=2"));
        response.headers_mut().append("x-multi", HeaderValue::from_static("one")); response.headers_mut().append("x-multi", HeaderValue::from_static("two")); response
    }))).await;
    let env = normal().await;
    let value = fetch(&env, &format!("{}/echo?q=%2B#fragment",local.url), "{method:'POST',headers:{'X-Custom':['a','b'],'X-Skip':null,Host:'virtual.test'},body:Buffer.from([0,1,2,255,0]).subarray(1,4),timeout:0}").await;
    assert_eq!(value["status"], 201);
    assert_eq!(value["message"], "Created");
    assert_eq!(value["buffer"], true);
    assert_eq!(value["headers"]["set-cookie"], json!(["a=1", "b=2"]));
    assert_eq!(value["headers"]["x-multi"], "one, two");
    let body: Value = serde_json::from_str(value["body"].as_str().unwrap()).unwrap();
    assert_eq!(body["method"], "POST");
    assert_eq!(body["path"], "/echo?q=%2B");
    assert_eq!(body["body"], "AQL/");
    assert_eq!(body["headers"]["host"], "virtual.test");
    assert_eq!(body["headers"]["x-custom"], "a,b");
    assert!(body["headers"].get("x-skip").is_none());
    assert!(
        body["headers"]["user-agent"]
            .as_str()
            .unwrap()
            .starts_with("Mozilla/5.0")
    );
    let value = fetch(
        &env,
        &format!("{}/echo", local.url),
        "{body:'中文',headers:{'User-Agent':'custom'}}",
    )
    .await;
    let body: Value = serde_json::from_str(value["body"].as_str().unwrap()).unwrap();
    assert_eq!(body["method"], "GET");
    assert_eq!(body["headers"]["user-agent"], "custom");
    assert_eq!(body["body"], STANDARD.encode("中文"));
    env.close().await.unwrap();
}

#[tokio::test]
async fn fetch默认不跳转并按follow上限返回最后一个响应() {
    let local = server(
        Router::new()
            .route(
                "/first",
                any(|| async { (StatusCode::FOUND, [("location", "/second")], "first") }),
            )
            .route(
                "/second",
                any(|| async {
                    (
                        StatusCode::TEMPORARY_REDIRECT,
                        [("location", "/final")],
                        "second",
                    )
                }),
            )
            .route(
                "/final",
                any(|request: AxumRequest| async move { request.method().to_string() }),
            ),
    )
    .await;
    let env = normal().await;
    assert_eq!(
        fetch(&env, &format!("{}/first", local.url), "{}").await["body"],
        "first"
    );
    assert_eq!(
        fetch(&env, &format!("{}/first", local.url), "{follow:1}").await["body"],
        "second"
    );
    let value = fetch(
        &env,
        &format!("{}/first", local.url),
        "{method:'POST',body:'data',follow:2}",
    )
    .await;
    assert_eq!(value["status"], 200);
    assert_eq!(value["body"], "GET");
    env.close().await.unwrap();
}

#[tokio::test]
async fn fetch透明gzip仅在未指定编码且非range和head时启用() {
    let mut compressed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    compressed.write_all("中文 gzip".as_bytes()).unwrap();
    let body = compressed.finish().unwrap();
    let length = body.len();
    let local = server(Router::new().route(
        "/gzip",
        get(move || {
            let body = body.clone();
            async move {
                let mut response = Response::new(axum::body::Body::from(body));
                response
                    .headers_mut()
                    .insert("content-encoding", HeaderValue::from_static("gzip"));
                response.headers_mut().insert(
                    "content-length",
                    HeaderValue::from_str(&length.to_string()).unwrap(),
                );
                response
            }
        }),
    ))
    .await;
    let env = normal().await;
    let value = fetch(&env, &format!("{}/gzip", local.url), "{}").await;
    assert_eq!(value["body"], "中文 gzip");
    assert!(value["headers"].get("content-encoding").is_none());
    assert!(value["headers"].get("content-length").is_none());
    for options in [
        "{headers:{'Accept-Encoding':'gzip'}}",
        "{headers:{Range:'bytes=0-'}}",
    ] {
        let value = fetch(&env, &format!("{}/gzip", local.url), options).await;
        assert!(value["hex"].as_str().unwrap().starts_with("1f8b"));
        assert_eq!(value["headers"]["content-encoding"], "gzip");
    }
    assert_eq!(
        fetch(&env, &format!("{}/gzip", local.url), "{method:'HEAD'}").await["body"],
        ""
    );
    env.close().await.unwrap();
}

#[tokio::test]
async fn fetch超时主动abort非法目标以及响应大小错误码() {
    let local = server(
        Router::new()
            .route(
                "/slow",
                get(|| async {
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    "ok"
                }),
            )
            .route("/large", get(|| async { "12345" })),
    )
    .await;
    let env = normal().await;
    assert_eq!(
        fetch(&env, &format!("{}/slow", local.url), "{timeout:10}").await["error"],
        "ETIMEDOUT"
    );
    assert_eq!(
        fetch(&env, &format!("{}/slow", local.url), "{abort:true}").await,
        json!({"error":"ECANCELED","response":null})
    );
    assert_eq!(fetch(&env, "not a URL", "{}").await["error"], "ECONNRESET");
    assert_eq!(
        fetch(&env, "file:///etc/passwd", "{}").await["error"],
        "ECONNRESET"
    );
    env.close().await.unwrap();
    let env = environment(
        NetworkConfig {
            allow_private: true,
            max_body_bytes: 3,
            ..NetworkConfig::default()
        },
        runtime_options(),
    )
    .await;
    assert_eq!(
        fetch(&env, &format!("{}/large", local.url), "{}").await["error"],
        "ERESPONSETOOLARGE"
    );
    env.close().await.unwrap();
}

#[tokio::test]
async fn fetch受限出站即使insecure也不能访问内网() {
    let local = server(Router::new().route("/", get(|| async { "must not connect" }))).await;
    let env = environment(NetworkConfig::default(), runtime_options()).await;
    assert_eq!(
        fetch(&env, &local.url, "{insecure:true}").await["error"],
        "ECONNRESET"
    );
    env.close().await.unwrap();
}

#[tokio::test]
async fn fetchinsecure能请求本地自签名tls而安全默认会拒绝() {
    use tokio::{
        io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader},
        net::TcpListener,
    };
    use tokio_rustls::{
        TlsAcceptor,
        rustls::{
            self,
            pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
        },
    };
    let key = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![key.cert.der().clone()],
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.signing_key.serialize_der())),
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "https://localhost:{}/",
        listener.local_addr().unwrap().port()
    );
    let task = tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                if let Ok(io) = acceptor.accept(socket).await {
                    let mut io = BufReader::new(io);
                    loop {
                        let mut line = String::new();
                        if io.read_line(&mut line).await.unwrap_or(0) == 0 {
                            return;
                        }
                        if line == "\r\n" {
                            break;
                        }
                    }
                    let _ = io
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                        .await;
                }
            });
        }
    });
    let _server = Server {
        url: url.clone(),
        task,
    };
    let env = normal().await;
    assert_eq!(fetch(&env, &url, "{}").await["error"], "ECONNRESET");
    assert_eq!(fetch(&env, &url, "{insecure:true}").await["body"], "ok");
    env.close().await.unwrap();
}

#[tokio::test]
async fn fetch资源额度不足同步回调busy且支持array_buffer输入() {
    let local = server(Router::new().route(
        "/slow",
        get(|| async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            "ok"
        }),
    ))
    .await;
    let env = environment(
        NetworkConfig {
            allow_private: true,
            ..NetworkConfig::default()
        },
        RuntimeOptions {
            max_pending_resources: 1,
            ..runtime_options()
        },
    )
    .await;
    let result = expression(
        &env,
        &format!(
            r#"new Promise(resolve => {{
        __host.fetch({{url:{url:?}}},()=>{{}});
        __host.fetch({{url:{url:?}}},(error,response)=>resolve([error.code,response]));
    }})"#,
            url = format!("{}/slow", local.url)
        ),
    )
    .await
    .unwrap();
    assert_eq!(result, json!(["EBUSY", null]));
    assert_eq!(
        expression(
            &env,
            "__host.hash('md5',new Uint8Array([97,98,99]).buffer).toString('hex')"
        )
        .await
        .unwrap(),
        "900150983cd24fb0d6963f7d28e17f72"
    );
    env.close().await.unwrap();
}

#[tokio::test]
async fn 取消一条http不必等待其它有效js调用退出() {
    use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let (started, start) = tokio::sync::oneshot::channel();
    let (closed, close) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let mut io = BufReader::new(listener.accept().await.unwrap().0);
        loop {
            let mut line = String::new();
            io.read_line(&mut line).await.unwrap();
            if line == "\r\n" {
                break;
            }
        }
        io.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\na")
            .await
            .unwrap();
        started.send(()).unwrap();
        let mut byte = [0];
        assert_eq!(io.read(&mut byte).await.unwrap(), 0);
        closed.send(()).unwrap();
    });
    let (signal, mut signals) = tokio::sync::mpsc::unbounded_channel();
    let env = Environment::new(
        OutboundClient::new(&NetworkConfig {
            allow_private: true,
            ..NetworkConfig::default()
        })
        .unwrap(),
        runtime_options(),
        Callbacks {
            log: Some(Arc::new(move |_, message| {
                let _ = signal.send(message.to_owned());
            })),
            ..Callbacks::default()
        },
    )
    .await
    .unwrap();
    env.load_scripts(vec![lxsc_jsrt::Script::new("prelude.js",PRELUDE),lxsc_jsrt::Script::new("functions.js",r#"
        globalThis.late = 0;
        globalThis.fetching = url => new Promise(resolve => __host.fetch({url},()=>{ late++; resolve(42); }));
        globalThis.burning = () => { __host.log('info','执行中'); const end = Date.now()+500; while(Date.now()<end) {} return 42; };
    "#)],CallOptions::default(),None).await.unwrap();
    let cancel = lxsc_jsrt::CancellationToken::new();
    let fetching = tokio::spawn({
        let env = env.clone();
        let cancel = cancel.clone();
        async move {
            env.call(
                "fetching",
                vec![json!(url)],
                CallOptions {
                    cancellation: cancel,
                    ..CallOptions::default()
                },
            )
            .await
        }
    });
    tokio::time::timeout(Duration::from_secs(1), start)
        .await
        .unwrap()
        .unwrap();
    let burning = tokio::spawn({
        let env = env.clone();
        async move { env.call("burning", vec![], CallOptions::default()).await }
    });
    assert_eq!(signals.recv().await.as_deref(), Some("执行中"));
    cancel.cancel();
    // VM 还在执行另一条调用，TCP 连接也必须独立关闭，而不是等 500ms 的 JS 宏任务结束。
    tokio::time::timeout(Duration::from_millis(200), close)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fetching.await.unwrap().unwrap_err(), JsError::Cancelled);
    assert_eq!(burning.await.unwrap().unwrap(), 42);
    assert_eq!(expression(&env, "late").await.unwrap(), 0);
    server.await.unwrap();
    env.close().await.unwrap();
}

#[tokio::test]
async fn 调用超时后的迟到fetch回调不会进入js且环境继续服务() {
    let (started, mut seen) = tokio::sync::mpsc::unbounded_channel();
    let local = server(Router::new().route(
        "/slow",
        get(move || {
            let started = started.clone();
            async move {
                let _ = started.send(());
                tokio::time::sleep(Duration::from_millis(150)).await;
                "late"
            }
        }),
    ))
    .await;
    let env = normal().await;
    env.evaluate("late.js",format!("globalThis.late = 0; globalThis.work = () => new Promise(resolve => __host.fetch({{url:{:?}}},(e,r) => {{ late++; resolve(r); }}));",format!("{}/slow",local.url)),CallOptions::default()).await.unwrap();
    let running = tokio::spawn({
        let env = env.clone();
        async move {
            env.call(
                "work",
                vec![],
                CallOptions::with_timeout(Duration::from_millis(50)),
            )
            .await
        }
    });
    tokio::time::timeout(Duration::from_secs(1), seen.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(running.await.unwrap().unwrap_err(), JsError::Timeout);
    assert_eq!(expression(&env, "42").await.unwrap(), 42);
    tokio::time::sleep(Duration::from_millis(180)).await;
    assert_eq!(expression(&env, "late").await.unwrap(), 0);
    env.close().await.unwrap();
}
