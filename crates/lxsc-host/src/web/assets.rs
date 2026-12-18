//! 嵌入式 SPA 与静态资源。调用前由入口按原始、未解码的 /web 路径段划定边界。

use axum::{
    body::Body,
    extract::Request,
    response::{IntoResponse, Response},
};
use http::{Method, StatusCode, header};

struct Asset {
    path: &'static str,
    bytes: &'static [u8],
    etag: &'static str,
    br: Option<(&'static [u8], &'static str)>,
    gz: Option<(&'static [u8], &'static str)>,
}

include!(concat!(env!("OUT_DIR"), "/web_assets.rs"));

fn mime(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "wasm" => "application/wasm",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn hashed(path: &str) -> bool {
    path.rsplit('/')
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .is_some_and(|(stem, _)| {
            stem.match_indices('-').any(|(index, _)| {
                let suffix = &stem[index + 1..];
                suffix.len() >= 8
                    && suffix
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            })
        })
}

fn not_modified(request: &Request, etag: &str) -> bool {
    request
        .headers()
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .any(|value| value == "*" || value.strip_prefix("W/").unwrap_or(value) == etag)
}

fn encoding_quality(request: &Request, encoding: &str) -> Option<f32> {
    let values = request
        .headers()
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','));
    let mut exact = None;
    let mut wildcard = None;
    for value in values {
        let mut parts = value.trim().split(';');
        let token = parts.next().unwrap_or("").trim();
        let mut q = 1.0;
        for parameter in parts {
            if let Some((name, value)) = parameter.trim().split_once('=')
                && name.trim().eq_ignore_ascii_case("q")
            {
                q = value
                    .trim()
                    .parse::<f32>()
                    .ok()
                    .filter(|q| (0.0..=1.0).contains(q))
                    .unwrap_or(0.0);
            }
        }
        if token.eq_ignore_ascii_case(encoding) {
            exact = Some(q);
        }
        if token == "*" {
            wildcard = Some(q);
        }
    }
    exact.or(wildcard)
}

fn serve_asset(request: &Request, asset: &Asset) -> Response {
    let has_variants = asset.br.is_some() || asset.gz.is_some();
    let accept_encoding = request.headers().contains_key(header::ACCEPT_ENCODING);
    let mut selected = (asset.bytes, asset.etag, None);
    if accept_encoding {
        let br_q = if asset.br.is_some() {
            encoding_quality(request, "br").unwrap_or(0.0)
        } else {
            0.0
        };
        let gz_q = if asset.gz.is_some() {
            encoding_quality(request, "gzip").unwrap_or(0.0)
        } else {
            0.0
        };
        // 未指定 identity 时作为兜底，优先使用任意正权重的压缩变体。
        let identity_q = encoding_quality(request, "identity");
        if br_q == 0.0 && gz_q == 0.0 && identity_q == Some(0.0) {
            return (
                StatusCode::NOT_ACCEPTABLE,
                [(header::VARY, "Accept-Encoding")],
            )
                .into_response();
        }
        if br_q > 0.0 && br_q >= gz_q && br_q >= identity_q.unwrap_or(0.0) {
            let (bytes, etag) = asset.br.unwrap();
            selected = (bytes, etag, Some("br"));
        } else if gz_q > 0.0 && gz_q >= identity_q.unwrap_or(0.0) {
            let (bytes, etag) = asset.gz.unwrap();
            selected = (bytes, etag, Some("gzip"));
        }
    }
    let (bytes, etag, encoding) = selected;
    let cached = not_modified(request, etag);
    let body = if cached || *request.method() == Method::HEAD {
        Body::empty()
    } else {
        Body::from(bytes)
    };
    let mut builder = Response::builder()
        .status(if cached {
            StatusCode::NOT_MODIFIED
        } else {
            StatusCode::OK
        })
        .header(header::CONTENT_TYPE, mime(asset.path))
        .header(header::ETAG, etag)
        .header(
            header::CACHE_CONTROL,
            if asset.path == "sw.js" {
                "no-cache, no-store, must-revalidate"
            } else if hashed(asset.path) {
                "public, max-age=31536000, immutable"
            } else {
                "no-cache"
            },
        )
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::REFERRER_POLICY, "no-referrer");
    if asset.path == "sw.js" {
        builder = builder.header("Service-Worker-Allowed", "/web/");
    }
    if has_variants || accept_encoding {
        builder = builder.header(header::VARY, header::ACCEPT_ENCODING);
    }
    if let Some(encoding) = encoding {
        builder = builder.header(header::CONTENT_ENCODING, encoding);
    }
    let mut response = builder.body(body).expect("嵌入资源的响应头有效");
    if !cached {
        response
            .headers_mut()
            .insert(header::CONTENT_LENGTH, bytes.len().into());
    }
    response
}

pub(super) fn serve(request: &Request) -> Response {
    let path = request.uri().path();
    if crate::router::matches_prefix(path, "/web/api") {
        return super::missing_api_response();
    }
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET, HEAD")],
        )
            .into_response();
    }
    if path == "/web" {
        let location = request
            .uri()
            .query()
            .map_or_else(|| "/web/".to_owned(), |query| format!("/web/?{query}"));
        return (
            StatusCode::TEMPORARY_REDIRECT,
            [(header::LOCATION, location)],
        )
            .into_response();
    }
    let relative = path.strip_prefix("/web/").expect("入口已经检查原始路径段");
    let asset = WEB_ASSETS
        .binary_search_by_key(&relative, |asset| asset.path)
        .ok()
        .map(|index| &WEB_ASSETS[index]);
    let asset = match asset {
        Some(asset) => asset,
        None if relative == "assets"
            || relative.starts_with("assets/")
            || relative
                .split('/')
                .any(|segment| segment.contains('.') || segment.contains('%')) =>
        {
            return StatusCode::NOT_FOUND.into_response();
        }
        None => WEB_ASSETS
            .iter()
            .find(|asset| asset.path == "index.html")
            .expect("构建期已检查 SPA 入口"),
    };
    serve_asset(request, asset)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Host, config::Config};

    fn request(method: Method, path: &str) -> Request {
        http::Request::builder()
            .method(method)
            .uri(path)
            .body(Body::empty())
            .unwrap()
    }

    #[test]
    fn 压缩变体协商权重_etag_vary与head长度正确() {
        static ASSET: Asset = Asset {
            path: "assets/test.js",
            bytes: b"plain",
            etag: "\"plain\"",
            br: Some((b"brotli", "\"br\"")),
            gz: Some((b"gzip", "\"gz\"")),
        };
        for (accept, expected, encoding, etag) in [
            ("br", b"brotli".as_slice(), Some("br"), "\"br\""),
            ("gzip", b"gzip".as_slice(), Some("gzip"), "\"gz\""),
            ("br, gzip", b"brotli".as_slice(), Some("br"), "\"br\""),
            ("br;q=0, gzip", b"gzip".as_slice(), Some("gzip"), "\"gz\""),
            ("*", b"brotli".as_slice(), Some("br"), "\"br\""),
            ("br;q=0, gzip;q=0", b"plain".as_slice(), None, "\"plain\""),
            ("", b"plain".as_slice(), None, "\"plain\""),
            (
                "br, identity;q=0",
                b"brotli".as_slice(),
                Some("br"),
                "\"br\"",
            ),
            (
                "gzip, identity;q=0",
                b"gzip".as_slice(),
                Some("gzip"),
                "\"gz\"",
            ),
            (
                "identity;q=0.8, br;q=0.5",
                b"plain".as_slice(),
                None,
                "\"plain\"",
            ),
            ("br;q=0.1", b"brotli".as_slice(), Some("br"), "\"br\""),
            (
                "*;q=0, identity;q=1",
                b"plain".as_slice(),
                None,
                "\"plain\"",
            ),
        ] {
            let mut req = request(Method::GET, "/web/assets/test.js");
            req.headers_mut()
                .insert(header::ACCEPT_ENCODING, accept.parse().unwrap());
            let response = serve_asset(&req, &ASSET);
            assert_eq!(response.headers()[header::ETAG], etag);
            assert_eq!(response.headers()[header::VARY], "accept-encoding");
            assert_eq!(
                response
                    .headers()
                    .get(header::CONTENT_ENCODING)
                    .map(|v| v.to_str().unwrap()),
                encoding
            );
            assert_eq!(
                response.headers()[header::CONTENT_LENGTH],
                expected.len().to_string()
            );
        }
        let mut head = request(Method::HEAD, "/web/assets/test.js");
        head.headers_mut()
            .insert(header::ACCEPT_ENCODING, "gzip".parse().unwrap());
        assert_eq!(
            serve_asset(&head, &ASSET).headers()[header::CONTENT_LENGTH],
            "4"
        );
        let mut conditional = request(Method::GET, "/web/assets/test.js");
        conditional
            .headers_mut()
            .insert(header::ACCEPT_ENCODING, "br".parse().unwrap());
        conditional
            .headers_mut()
            .insert(header::IF_NONE_MATCH, "\"br\"".parse().unwrap());
        assert_eq!(
            serve_asset(&conditional, &ASSET).status(),
            StatusCode::NOT_MODIFIED
        );
        assert_eq!(
            serve(&request(Method::GET, "/web/assets/test.js.br")).status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            serve(&request(Method::GET, "/web/assets/test.js.gz")).status(),
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn 禁用identity且无可接受变体返回406并保留vary() {
        for (br, gz) in [
            (None, None),
            (
                Some((b"brotli".as_slice(), "\"br\"")),
                Some((b"gzip".as_slice(), "\"gz\"")),
            ),
        ] {
            let asset = Asset {
                path: "test.txt",
                bytes: b"plain",
                etag: "\"plain\"",
                br,
                gz,
            };
            for accept in ["identity;q=0", "*;q=0", "br;q=0, gzip;q=0, identity;q=0"] {
                for method in [Method::GET, Method::HEAD] {
                    let mut req = request(method, "/web/test.txt");
                    req.headers_mut()
                        .insert(header::ACCEPT_ENCODING, accept.parse().unwrap());
                    let response = serve_asset(&req, &asset);
                    assert_eq!(response.status(), StatusCode::NOT_ACCEPTABLE, "{accept}");
                    assert_eq!(response.headers()[header::VARY], "Accept-Encoding");
                }
            }
            for accept in [None, Some("")] {
                let mut req = request(Method::GET, "/web/test.txt");
                if let Some(accept) = accept {
                    req.headers_mut()
                        .insert(header::ACCEPT_ENCODING, accept.parse().unwrap());
                }
                let response = serve_asset(&req, &asset);
                assert_eq!(response.status(), StatusCode::OK);
                assert_eq!(
                    axum::body::to_bytes(response.into_body(), usize::MAX)
                        .await
                        .unwrap()
                        .as_ref(),
                    b"plain"
                );
            }
        }
    }

    #[test]
    fn vite哈希中的连字符与中文资源名都可安全识别() {
        assert!(hashed("assets/Stats-B1Ab-ckD.js"));
        assert!(hashed("assets/中文-B1Ab_ckD.css"));
        assert!(!hashed("favicon.svg"));
        assert!(!hashed("assets/missing.js"));
    }

    #[tokio::test]
    async fn 单页路由和_head共享入口但没有正文() {
        let index = WEB_ASSETS
            .iter()
            .find(|asset| asset.path == "index.html")
            .unwrap();
        for path in [
            "/web/",
            "/web/login",
            "/web/playlists/pl-example",
            "/web/admin/plugins",
        ] {
            for method in [Method::GET, Method::HEAD] {
                let response = serve(&request(method.clone(), path));
                assert_eq!(response.status(), StatusCode::OK);
                assert_eq!(
                    response.headers()[header::CONTENT_TYPE],
                    "text/html; charset=utf-8"
                );
                assert_eq!(response.headers()[header::CACHE_CONTROL], "no-cache");
                assert_eq!(
                    response.headers()[header::CONTENT_LENGTH],
                    index.bytes.len().to_string()
                );
                let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap();
                assert_eq!(
                    bytes.as_ref(),
                    if method == Method::HEAD {
                        &[]
                    } else {
                        index.bytes
                    }
                );
            }
        }
        for method in [Method::GET, Method::HEAD] {
            let response = serve(&request(method, "/web?next=discover"));
            assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
            assert_eq!(response.headers()[header::LOCATION], "/web/?next=discover");
        }
    }

    #[tokio::test]
    async fn 哈希资源缓存_etag协商和缺失资源不回落_spa() {
        let asset = WEB_ASSETS
            .iter()
            .find(|asset| asset.path.starts_with("assets/") && asset.path.ends_with(".js"))
            .unwrap();
        let path = format!("/web/{}", asset.path);
        let response = serve(&request(Method::GET, &path));
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "public, max-age=31536000, immutable"
        );
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/javascript; charset=utf-8"
        );
        assert!(!asset.etag.starts_with("W/"));
        assert_eq!(
            axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap()
                .as_ref(),
            asset.bytes
        );
        for method in [Method::GET, Method::HEAD] {
            for condition in [
                asset.etag.to_owned(),
                format!("\"old-version\", W/{}", asset.etag),
                "*".into(),
            ] {
                let mut request = request(method.clone(), &path);
                request
                    .headers_mut()
                    .insert(header::IF_NONE_MATCH, condition.parse().unwrap());
                let response = serve(&request);
                assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
                assert!(!response.headers().contains_key(header::CONTENT_LENGTH));
                assert!(
                    axum::body::to_bytes(response.into_body(), usize::MAX)
                        .await
                        .unwrap()
                        .is_empty()
                );
            }
        }
        for path in [
            "/web/assets/missing.js",
            "/web/missing.png",
            "/web/assets/",
            "/web/%2e%2e/index.html",
        ] {
            assert_eq!(
                serve(&request(Method::GET, path)).status(),
                StatusCode::NOT_FOUND
            );
        }
        for method in [
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
            Method::TRACE,
        ] {
            for path in ["/web", "/web/", &path, "/web/login"] {
                let response = serve(&request(method.clone(), path));
                assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
                assert_eq!(response.headers()[header::ALLOW], "GET, HEAD");
            }
        }
    }

    #[test]
    fn webmanifest和service_worker响应头正确() {
        assert_eq!(
            mime("manifest.webmanifest"),
            "application/manifest+json; charset=utf-8"
        );
        static WORKER: Asset = Asset {
            path: "sw.js",
            bytes: b"self.skipWaiting()",
            etag: "\"sw\"",
            br: None,
            gz: None,
        };
        let response = serve_asset(&request(Method::GET, "/web/sw.js"), &WORKER);
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "no-cache, no-store, must-revalidate"
        );
        assert_eq!(response.headers()["Service-Worker-Allowed"], "/web/");
    }

    #[tokio::test]
    async fn 真实宿主_http交付_spa资源与_json接口错误() {
        let directory = tempfile::Builder::new()
            .prefix("lx-web-")
            .tempdir_in("/tmp")
            .unwrap();
        let config = Config {
            data_dir: directory.path().to_owned(),
            listen: "127.0.0.1:0".into(),
            admin_password: "web-integration-password".into(),
            ..Config::default()
        };
        let host = Host::start(config).await.unwrap();
        let origin = format!("http://{}", host.local_addr());
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .unwrap();
        let response = client.get(format!("{origin}/")).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(response.headers()[header::LOCATION], "/web/");
        let response = client.get(format!("{origin}/web/")).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let html = response.text().await.unwrap();
        assert!(html.contains("id=\"app\""));
        assert!(html.contains("/web/assets/"));
        let asset = WEB_ASSETS
            .iter()
            .find(|asset| asset.path.ends_with(".js"))
            .unwrap();
        let url = format!("{origin}/web/{}", asset.path);
        let response = client.get(&url).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.bytes().await.unwrap().as_ref(), asset.bytes);
        let response = client.head(&url).send().await.unwrap();
        assert_eq!(
            response.headers()[header::CONTENT_LENGTH],
            asset.bytes.len().to_string()
        );
        assert!(response.bytes().await.unwrap().is_empty());
        let response = client
            .get(&url)
            .header(header::IF_NONE_MATCH, asset.etag)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
        assert!(response.bytes().await.unwrap().is_empty());
        for path in ["/web/api", "/web/api/", "/web/api/不存在"] {
            let response = client.get(format!("{origin}{path}")).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            assert_eq!(
                response.json::<serde_json::Value>().await.unwrap(),
                serde_json::json!({"error":{"code":"not_found","message":"接口不存在"}})
            );
        }
        host.shutdown().await.unwrap();
    }
}
