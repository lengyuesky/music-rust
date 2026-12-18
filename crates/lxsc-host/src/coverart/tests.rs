//! 纯合成图片、临时数据库和本地 CONNECT 代理，不访问公网。

use std::{
    io::Cursor,
    net::Ipv4Addr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use ::image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    task::JoinHandle,
};

use super::*;

pub(crate) fn png(width: u32, height: u32) -> Bytes {
    encoded(ImageFormat::Png, width, height)
}
fn encoded(format: ImageFormat, width: u32, height: u32) -> Bytes {
    let image = DynamicImage::ImageRgba8(RgbaImage::from_pixel(
        width,
        height,
        Rgba([40, 80, 120, 255]),
    ));
    let mut output = Cursor::new(Vec::new());
    if format == ImageFormat::Jpeg {
        ::image::codecs::jpeg::JpegEncoder::new(&mut output)
            .encode_image(&image.to_rgb8())
            .unwrap();
    } else {
        image.write_to(&mut output, format).unwrap();
    }
    output.into_inner().into()
}

pub(crate) async fn seed_users(db: &Db) {
    // 此夹具显式把 for_test 的管理员替换为非管理员所有者，另外建立读者与管理员。
    db.main_write_tx(|tx| {
        tx.execute_batch("INSERT INTO users(id, name, password_enc, credential_version, is_admin, created_at) VALUES
            (1, 'owner', 'unused-test-password', 'v1', 0, 0),
            (2, 'reader', 'unused-test-password', 'v2', 0, 0),
            (3, 'manager', 'unused-test-password', 'v3', 1, 0)
            ON CONFLICT(id) DO UPDATE SET name=excluded.name, password_enc=excluded.password_enc,
                credential_version=excluded.credential_version, is_admin=excluded.is_admin;")?;
        Ok(())
    }).await.unwrap();
}

pub(crate) async fn seed_cover(db: &Db, public: bool) {
    let data = png(12, 8);
    db.main_write_tx(move |tx| {
        tx.execute("INSERT INTO playlist_covers(id, user_id, content_type, data, created_at) VALUES ('uploaded', 1, 'image/png', ?1, 1700000000000)", [&data[..]])?;
        tx.execute("INSERT INTO playlists(id, user_id, name, public, cover_id, created_at, updated_at) VALUES ('pl-test', 1, '测试歌单', ?1, 'uploaded', 0, 0)", [public])?;
        Ok(())
    }).await.unwrap();
}

#[test]
fn 六种格式都实际解码并拒绝非图和截断图() {
    for format in [
        ImageFormat::Jpeg,
        ImageFormat::Png,
        ImageFormat::Gif,
        ImageFormat::WebP,
        ImageFormat::Bmp,
        ImageFormat::Ico,
    ] {
        let data = encoded(format, 8, 4);
        let picture = prepare_image(data.clone(), ImageOrigin::Original, None, None, None).unwrap();
        assert_eq!(picture.content_type, image::content_type(format).unwrap());
        assert_eq!(picture.data, data);
        assert!(
            prepare_image(
                data.slice(..data.len().min(12)),
                ImageOrigin::Original,
                None,
                None,
                None
            )
            .is_err()
        );
    }
    for data in [
        &b"<html>error</html>"[..],
        &b"<svg xmlns='x'/>"[..],
        &b"{\"error\":true}"[..],
        &b"\xff\xd8\xff"[..],
        &b""[..],
    ] {
        assert!(
            prepare_image(
                Bytes::copy_from_slice(data),
                ImageOrigin::Original,
                None,
                None,
                None
            )
            .is_err()
        );
    }
}

#[test]
fn 上传只接受_jpeg和_png且执行五兆上限() {
    for format in [
        ImageFormat::Jpeg,
        ImageFormat::Png,
        ImageFormat::Gif,
        ImageFormat::WebP,
        ImageFormat::Bmp,
        ImageFormat::Ico,
    ] {
        let result = prepare_image(
            encoded(format, 8, 4),
            ImageOrigin::Uploaded,
            None,
            None,
            Some("id".into()),
        );
        assert_eq!(
            result.is_ok(),
            matches!(format, ImageFormat::Jpeg | ImageFormat::Png)
        );
    }
    assert!(
        prepare_image(
            vec![0; image::MAX_UPLOAD_BYTES + 1].into(),
            ImageOrigin::Uploaded,
            None,
            None,
            None
        )
        .is_err()
    );
}

#[test]
fn 字节数和像素上限在完整解码前检查() {
    assert!(
        prepare_image(
            vec![0; MAX_COVER_BYTES + 1].into(),
            ImageOrigin::Original,
            None,
            None,
            None
        )
        .is_err()
    );
    let mut data = png(8, 4).to_vec();
    data[16..20].copy_from_slice(&5000_u32.to_be_bytes());
    data[20..24].copy_from_slice(&5000_u32.to_be_bytes());
    let mut crc = !0_u32;
    for byte in &data[12..29] {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb88320 & 0_u32.wrapping_sub(crc & 1));
        }
    }
    data[29..33].copy_from_slice(&(!crc).to_be_bytes());
    assert!(prepare_image(data.into(), ImageOrigin::Original, None, None, None).is_err());
}

#[test]
fn 缩放保持比例不放大且尺寸变体校验值不同() {
    let data = png(12, 8);
    let original =
        prepare_image(data.clone(), ImageOrigin::Original, Some(100), None, None).unwrap();
    assert_eq!(original.data, data);
    let scaled = prepare_image(data, ImageOrigin::Original, Some(3), None, None).unwrap();
    let dimensions = ::image::load_from_memory(&scaled.data).unwrap();
    assert_eq!((dimensions.width(), dimensions.height()), (3, 2));
    assert_ne!(scaled.etag, original.etag);
    let jpeg = prepare_image(
        encoded(ImageFormat::Jpeg, 12, 8),
        ImageOrigin::Original,
        Some(3),
        None,
        None,
    )
    .unwrap();
    assert_eq!(jpeg.content_type, "image/jpeg");
    assert_eq!(normalize_size(Some(u32::MAX)), Some(4096));
}

#[test]
fn 动图逐帧校验并限制帧数且缩略图取首帧() {
    fn animated(count: usize) -> Bytes {
        let mut data = Vec::new();
        {
            let mut encoder = ::image::codecs::gif::GifEncoder::new(&mut data);
            encoder
                .encode_frames((0..count).map(|_| {
                    ::image::Frame::new(RgbaImage::from_pixel(2, 2, Rgba([40, 80, 120, 255])))
                }))
                .unwrap();
        }
        data.into()
    }
    let data = animated(3);
    assert_eq!(
        prepare_image(data.clone(), ImageOrigin::Original, None, None, None)
            .unwrap()
            .data,
        data
    );
    assert!(
        prepare_image(
            data.slice(..data.len() - 15),
            ImageOrigin::Original,
            None,
            None,
            None
        )
        .is_err()
    );
    let small = prepare_image(data, ImageOrigin::Original, Some(1), None, None).unwrap();
    assert_eq!(small.content_type, "image/png");
    assert!(prepare_image(animated(257), ImageOrigin::Original, None, None, None).is_err());
}

#[test]
fn 占位图稳定无校验值且按小尺寸缩放() {
    let first = placeholder(None);
    assert_eq!(first.data, placeholder(None).data);
    assert_eq!(first.origin, ImageOrigin::Placeholder);
    assert!(first.etag.is_none() && first.last_modified.is_none());
    let small = placeholder(Some(32));
    let decoded = ::image::load_from_memory(&small.data).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (32, 32));
}

struct Proxy(JoinHandle<()>);
impl Drop for Proxy {
    fn drop(&mut self) {
        self.0.abort();
    }
}
struct Reply {
    status: u16,
    data: Bytes,
    content_type: &'static str,
}
async fn proxy(
    reply: impl Fn(&str) -> Reply + Send + Sync + 'static,
) -> (String, Proxy, Arc<AtomicUsize>) {
    proxy_with_target(move |target, path| {
        assert_eq!(target, "1.1.1.1:80");
        reply(path)
    })
    .await
}

async fn proxy_with_target(
    reply: impl Fn(&str, &str) -> Reply + Send + Sync + 'static,
) -> (String, Proxy, Arc<AtomicUsize>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let callback = Arc::new(reply);
    let count = calls.clone();
    let task = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let reply = callback.clone();
            let count = count.clone();
            tokio::spawn(async move {
                let mut io = BufReader::new(stream);
                let mut line = String::new();
                io.read_line(&mut line).await.unwrap();
                assert!(line.starts_with("CONNECT "), "{line}");
                let target = line.split_whitespace().nth(1).unwrap().to_owned();
                assert_eq!(line, format!("CONNECT {target} HTTP/1.1\r\n"));
                loop {
                    line.clear();
                    io.read_line(&mut line).await.unwrap();
                    if line == "\r\n" {
                        break;
                    }
                }
                io.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                    .await
                    .unwrap();
                line.clear();
                io.read_line(&mut line).await.unwrap();
                let path = line.split_whitespace().nth(1).unwrap().to_owned();
                loop {
                    line.clear();
                    io.read_line(&mut line).await.unwrap();
                    if line == "\r\n" {
                        break;
                    }
                }
                count.fetch_add(1, Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(20)).await;
                let response = reply(&target, &path);
                io.write_all(
                    format!(
                        "HTTP/1.1 {} OK\r\nContent-Type: {}\r\nContent-Length: {}\r\n\r\n",
                        response.status,
                        response.content_type,
                        response.data.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
                io.write_all(&response.data).await.unwrap();
            });
        }
    });
    (address, Proxy(task), calls)
}

async fn service(directory: &std::path::Path, proxy: String) -> CoverService {
    service_with_settings(directory, proxy).await.0
}

async fn service_with_settings(
    directory: &std::path::Path,
    proxy: String,
) -> (CoverService, crate::settings::SettingsService) {
    let state = crate::AppState::for_test(directory).await;
    state
        .settings
        .update(
            serde_json::json!({"networkAllowPrivate": false})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await
        .unwrap();
    let config = Config {
        data_dir: directory.to_owned(),
        proxy: Some(proxy),
        ..Config::default()
    };
    let settings = state.settings.clone();
    let cover = CoverService::new(
        &config,
        state.db.clone(),
        OutboundClient::new(&config, settings.clone()),
    );
    (cover, settings)
}
fn remote(primary: &str, fallback: Option<&str>) -> ResolvedCover {
    ResolvedCover::Remote(RemoteCoverUrls {
        primary: Some(primary.into()),
        fallback: fallback.map(str::to_owned),
    })
}

#[tokio::test]
async fn 抓取嗅探内容而不信任上游类型且磁盘命中不再次下载() {
    let directory = tempfile::tempdir().unwrap();
    let picture = png(12, 8);
    let wanted = picture.clone();
    let (address, _proxy, calls) = proxy(move |_| Reply {
        status: 200,
        data: picture.clone(),
        content_type: "text/html",
    })
    .await;
    let cover = service(directory.path(), address.clone()).await;
    for _ in 0..2 {
        assert_eq!(
            cover
                .image(1, remote("http://1.1.1.1/picture", None), None)
                .await
                .data,
            wanted
        );
    }
    drop(cover);
    let cover = service(directory.path(), address).await;
    assert_eq!(
        cover
            .image(1, remote("http://1.1.1.1/picture", None), None)
            .await
            .data,
        wanted
    );
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn 首选失败后抓自定义回落并支持一次图片_url引用() {
    let directory = tempfile::tempdir().unwrap();
    let picture = png(12, 8);
    let wanted = picture.clone();
    let (address, _proxy, calls) = proxy(move |path| match path {
        "/primary" => Reply {
            status: 502,
            data: Bytes::new(),
            content_type: "text/plain",
        },
        "/fallback" => Reply {
            status: 200,
            data: Bytes::from_static(b"{\"data\":{\"url\":\"http://1.1.1.1/image\"}}"),
            content_type: "application/json",
        },
        "/image" => Reply {
            status: 200,
            data: picture.clone(),
            content_type: "image/png",
        },
        _ => panic!("意外请求 {path}"),
    })
    .await;
    let cover = service(directory.path(), address).await;
    for _ in 0..2 {
        let image = cover
            .image(
                1,
                remote("http://1.1.1.1/primary", Some("http://1.1.1.1/fallback")),
                None,
            )
            .await;
        assert_eq!(image.origin, ImageOrigin::Custom);
        assert_eq!(image.data, wanted);
    }
    assert_eq!(calls.load(Ordering::Relaxed), 3);
}

#[tokio::test]
async fn 同图并发抓取合并且失败结论不反复请求上游() {
    let directory = tempfile::tempdir().unwrap();
    let picture = png(12, 8);
    let (address, _proxy, calls) = proxy(move |path| Reply {
        status: if path == "/bad" { 502 } else { 200 },
        data: picture.clone(),
        content_type: "image/png",
    })
    .await;
    let cover = service(directory.path(), address).await;
    let mut jobs = Vec::new();
    for _ in 0..12 {
        let cover = cover.clone();
        jobs.push(tokio::spawn(async move {
            cover
                .image(1, remote("http://1.1.1.1/ok", None), Some(4))
                .await
        }));
    }
    for job in jobs {
        assert_eq!(job.await.unwrap().origin, ImageOrigin::Original);
    }
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    for _ in 0..2 {
        assert_eq!(
            cover
                .image(1, remote("http://1.1.1.1/bad", None), None)
                .await
                .origin,
            ImageOrigin::Placeholder
        );
    }
    assert_eq!(calls.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn 私网开关双向隔离失败缓存磁盘与自定义回落引用() {
    let directory = tempfile::tempdir().unwrap();
    // 三张不同的图片同时证明原始回环、Fake-IP 与自定义引用确实走了各自的源。
    let pictures = [png(12, 8), png(9, 6), png(6, 4)];
    let wanted = pictures.clone();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    let failing = Arc::new(AtomicBool::new(false));
    let failure = failing.clone();
    let (address, _proxy, calls) = proxy_with_target(move |target, path| {
        recorded
            .lock()
            .unwrap()
            .push((target.to_owned(), path.to_owned()));
        match (target, path) {
            ("127.0.0.1:80", "/image") => Reply {
                status: 200,
                data: pictures[0].clone(),
                content_type: "image/png",
            },
            ("198.18.0.124:80", "/image") => Reply {
                status: 200,
                data: pictures[1].clone(),
                content_type: "image/png",
            },
            ("1.1.1.1:80", "/reference") => Reply {
                status: if failure.load(Ordering::Relaxed) {
                    502
                } else {
                    200
                },
                data: Bytes::from_static(b"http://127.0.0.1/private"),
                content_type: "text/plain",
            },
            ("127.0.0.1:80", "/private") => Reply {
                status: 200,
                data: pictures[2].clone(),
                content_type: "image/png",
            },
            _ => panic!("意外请求 {target}{path}"),
        }
    })
    .await;
    let (cover, settings) = service_with_settings(directory.path(), address.clone()).await;
    assert!(!settings.snapshot().network_allow_private);
    let sources = || {
        [
            remote("http://127.0.0.1/image", None),
            remote("http://198.18.0.124/image", None),
            ResolvedCover::Remote(RemoteCoverUrls {
                primary: None,
                fallback: Some("http://1.1.1.1/reference".into()),
            }),
        ]
    };
    let started = tokio::time::Instant::now();
    for _ in 0..2 {
        for source in sources() {
            let image = cover.image(1, source, None).await;
            assert_eq!(image.origin, ImageOrigin::Placeholder);
            assert_eq!(image.data, placeholder(None).data);
        }
    }
    // 重复请求命中 public 的 UnsafeTarget 失败结论；仅公网引用入口曾被下载。
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(
        *requests.lock().unwrap(),
        vec![("1.1.1.1:80".to_owned(), "/reference".to_owned())]
    );
    settings
        .update(
            serde_json::json!({"networkAllowPrivate": true})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await
        .unwrap();
    for _ in 0..2 {
        for (index, source) in sources().into_iter().enumerate() {
            let image = cover.image(1, source, None).await;
            assert_eq!(
                image.origin,
                if index == 2 {
                    ImageOrigin::Custom
                } else {
                    ImageOrigin::Original
                }
            );
            assert_eq!(image.data, wanted[index]);
        }
    }
    assert!(started.elapsed() < Duration::from_secs(30));
    assert_eq!(calls.load(Ordering::Relaxed), 5);
    assert_eq!(
        *requests.lock().unwrap(),
        vec![
            ("1.1.1.1:80".to_owned(), "/reference".to_owned()),
            ("127.0.0.1:80".to_owned(), "/image".to_owned()),
            ("198.18.0.124:80".to_owned(), "/image".to_owned()),
            ("1.1.1.1:80".to_owned(), "/reference".to_owned()),
            ("127.0.0.1:80".to_owned(), "/private".to_owned()),
        ]
    );
    let cached = std::fs::read_dir(directory.path().join("covers"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect::<Vec<_>>();
    assert_eq!(cached.len(), 3);
    settings
        .update(
            serde_json::json!({"networkAllowPrivate": false})
                .as_object()
                .unwrap()
                .clone(),
        )
        .await
        .unwrap();
    for _ in 0..2 {
        for source in sources() {
            let image = cover.image(1, source, None).await;
            assert_eq!(image.origin, ImageOrigin::Placeholder);
            assert_eq!(image.data, placeholder(None).data);
        }
    }
    assert_eq!(calls.load(Ordering::Relaxed), 5);
    drop(cover);

    // 清掉 SharedWork 的 public 失败结论，不能让它掩盖 private 新鲜磁盘图的串用。
    let cover = service(directory.path(), address.clone()).await;
    for _ in 0..2 {
        for source in sources() {
            let image = cover.image(1, source, None).await;
            assert_eq!(image.origin, ImageOrigin::Placeholder);
            assert_eq!(image.data, placeholder(None).data);
        }
    }
    assert_eq!(calls.load(Ordering::Relaxed), 6);
    assert_eq!(
        requests.lock().unwrap()[5],
        ("1.1.1.1:80".to_owned(), "/reference".to_owned())
    );
    drop(cover);

    // 公网引用入口故障属于可用旧图兜底的 Upstream，仍不能读取 private 范围的旧图。
    for path in cached {
        let mut metadata: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        metadata["fetched_at"] = (crate::db::now_ms() - 15 * 60 * 1000 - 1).into();
        std::fs::write(path, serde_json::to_vec(&metadata).unwrap()).unwrap();
    }
    failing.store(true, Ordering::Relaxed);
    let cover = service(directory.path(), address).await;
    for _ in 0..2 {
        for source in sources() {
            let image = cover.image(1, source, None).await;
            assert_eq!(image.origin, ImageOrigin::Placeholder);
            assert_eq!(image.data, placeholder(None).data);
        }
    }
    assert_eq!(calls.load(Ordering::Relaxed), 7);
    assert_eq!(
        requests.lock().unwrap()[6],
        ("1.1.1.1:80".to_owned(), "/reference".to_owned())
    );
}

#[tokio::test]
async fn 上游故障使用一天内的旧图并保留原校验值() {
    let directory = tempfile::tempdir().unwrap();
    let picture = png(12, 8);
    let failing = Arc::new(AtomicBool::new(false));
    let failure = failing.clone();
    let (address, _proxy, calls) = proxy(move |_| Reply {
        status: if failure.load(Ordering::Relaxed) {
            502
        } else {
            200
        },
        data: picture.clone(),
        content_type: "image/png",
    })
    .await;
    let cover = service(directory.path(), address.clone()).await;
    let fresh = cover
        .image(1, remote("http://1.1.1.1/stale", None), None)
        .await;
    drop(cover);
    for entry in std::fs::read_dir(directory.path().join("covers")).unwrap() {
        let entry = entry.unwrap();
        if entry.path().extension().is_some_and(|v| v == "json") {
            let mut metadata: serde_json::Value =
                serde_json::from_slice(&std::fs::read(entry.path()).unwrap()).unwrap();
            metadata["fetched_at"] = (crate::db::now_ms() - 15 * 60 * 1000 - 1).into();
            std::fs::write(entry.path(), serde_json::to_vec(&metadata).unwrap()).unwrap();
        }
    }
    failing.store(true, Ordering::Relaxed);
    let cover = service(directory.path(), address).await;
    for _ in 0..2 {
        let stale = cover
            .image(1, remote("http://1.1.1.1/stale", None), None)
            .await;
        assert_eq!(stale.origin, ImageOrigin::Stale);
        assert_eq!(stale.etag, fresh.etag);
    }
    assert_eq!(calls.load(Ordering::Relaxed), 2);
}

#[test]
fn 图床尺寸改写只适用已知主机且保留已有查询串() {
    assert!(
        sized_address("https://p2.music.126.net/a.png", Some(160))
            .ends_with("?imageView&thumbnail=160x160&type=jpg&quality=85")
    );
    for url in [
        "https://p2.music.126.net/a.png?",
        "https://p2.music.126.net/a.png?param=90y",
        "https://music.126.net.example/a.png",
        "https://other.test/a.png",
    ] {
        assert_eq!(sized_address(url, Some(160)), url);
    }
}
