//! 有界的纯 Rust 图片解码与缩放；不信任 Content-Type，不交付 HTML、SVG 或错误 JSON。

use std::{
    io::Cursor,
    sync::OnceLock,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use image::{
    AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader, Rgba, RgbaImage,
    imageops::FilterType,
};
use lxsc_outbound::Bytes;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::CoverFailure;

pub(crate) const MAX_COVER_BYTES: usize = 8 << 20;
pub(crate) const MAX_UPLOAD_BYTES: usize = 5 << 20;
pub(crate) const MAX_PIXELS: u64 = 16_000_000;
const MAX_DECODE_BYTES: u64 = 64 << 20;
// 逐帧验证动图，避免把畸形后续帧交给客户端；额外限制总解码工作量。
const MAX_ANIMATION_FRAMES: usize = 256;
const MAX_ANIMATION_PIXELS: u64 = 64_000_000;
/// size 表示最大边长，不放大；过大的请求归到此上限，避免无限尺寸变体。
pub(crate) const MAX_EDGE: u32 = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ImageOrigin {
    Original,
    Custom,
    Uploaded,
    Board,
    Stale,
    Placeholder,
}

#[derive(Clone)]
pub(crate) struct CoverImage {
    pub(crate) data: Bytes,
    pub(crate) content_type: &'static str,
    pub(crate) etag: Option<String>,
    pub(crate) last_modified: Option<SystemTime>,
    pub(crate) origin: ImageOrigin,
}

pub(crate) fn normalize_size(size: Option<u32>) -> Option<u32> {
    size.filter(|size| *size > 0).map(|size| size.min(MAX_EDGE))
}

pub(crate) fn content_type(format: ImageFormat) -> Option<&'static str> {
    match format {
        ImageFormat::Jpeg => Some("image/jpeg"),
        ImageFormat::Png => Some("image/png"),
        ImageFormat::Gif => Some("image/gif"),
        ImageFormat::WebP => Some("image/webp"),
        ImageFormat::Bmp => Some("image/bmp"),
        ImageFormat::Ico => Some("image/x-icon"),
        _ => None,
    }
}

pub(crate) fn known_content_type(value: &str) -> Option<&'static str> {
    [
        ImageFormat::Jpeg,
        ImageFormat::Png,
        ImageFormat::Gif,
        ImageFormat::WebP,
        ImageFormat::Bmp,
        ImageFormat::Ico,
    ]
    .into_iter()
    .filter_map(content_type)
    .find(|mime| *mime == value)
}

pub(crate) fn digest(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}
fn etag(data: &[u8]) -> String {
    format!("\"{}\"", hex::encode(&Sha256::digest(data)[..16]))
}

fn decode(data: &[u8], uploaded: bool) -> Result<(DynamicImage, ImageFormat), CoverFailure> {
    let max_bytes = if uploaded {
        MAX_UPLOAD_BYTES
    } else {
        MAX_COVER_BYTES
    };
    if data.is_empty() || data.len() > max_bytes {
        return Err(CoverFailure::InvalidImage);
    }
    let format = image::guess_format(data).map_err(|_| CoverFailure::InvalidImage)?;
    if content_type(format).is_none()
        || (uploaded && !matches!(format, ImageFormat::Jpeg | ImageFormat::Png))
    {
        return Err(CoverFailure::InvalidImage);
    }
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    if format == ImageFormat::Gif {
        let mut decoder = image::codecs::gif::GifDecoder::new(Cursor::new(data))
            .map_err(|_| CoverFailure::InvalidImage)?;
        decoder
            .set_limits(limits)
            .map_err(|_| CoverFailure::InvalidImage)?;
        check_dimensions(decoder.dimensions())?;
        return Ok((decode_frames(decoder)?, format));
    }
    if format == ImageFormat::WebP {
        let mut decoder = image::codecs::webp::WebPDecoder::new(Cursor::new(data))
            .map_err(|_| CoverFailure::InvalidImage)?;
        decoder
            .set_limits(limits)
            .map_err(|_| CoverFailure::InvalidImage)?;
        check_dimensions(decoder.dimensions())?;
        let image = if decoder.has_animation() {
            decode_frames(decoder)?
        } else {
            DynamicImage::from_decoder(decoder).map_err(|_| CoverFailure::InvalidImage)?
        };
        return Ok((image, format));
    }
    let mut reader = ImageReader::with_format(Cursor::new(data), format);
    reader.limits(limits);
    let decoder = reader
        .into_decoder()
        .map_err(|_| CoverFailure::InvalidImage)?;
    check_dimensions(decoder.dimensions())?;
    let image = DynamicImage::from_decoder(decoder).map_err(|_| CoverFailure::InvalidImage)?;
    Ok((image, format))
}

fn check_dimensions((width, height): (u32, u32)) -> Result<(), CoverFailure> {
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_PIXELS {
        Err(CoverFailure::InvalidImage)
    } else {
        Ok(())
    }
}

fn decode_frames<'a>(decoder: impl AnimationDecoder<'a>) -> Result<DynamicImage, CoverFailure> {
    let mut first = None;
    let mut pixels = 0_u64;
    for (index, frame) in decoder.into_frames().enumerate() {
        if index >= MAX_ANIMATION_FRAMES {
            return Err(CoverFailure::InvalidImage);
        }
        let frame = frame.map_err(|_| CoverFailure::InvalidImage)?.into_buffer();
        check_dimensions(frame.dimensions())?;
        pixels += u64::from(frame.width()) * u64::from(frame.height());
        if pixels > MAX_ANIMATION_PIXELS {
            return Err(CoverFailure::InvalidImage);
        }
        if first.is_none() {
            first = Some(DynamicImage::ImageRgba8(frame));
        }
    }
    first.ok_or(CoverFailure::InvalidImage)
}

pub(crate) fn prepare_image(
    data: Bytes,
    origin: ImageOrigin,
    size: Option<u32>,
    last_modified: Option<SystemTime>,
    uploaded_id: Option<String>,
) -> Result<CoverImage, CoverFailure> {
    let (image, format) = decode(&data, origin == ImageOrigin::Uploaded)?;
    let resize = normalize_size(size).filter(|edge| image.width().max(image.height()) > *edge);
    let (data, mime) = if let Some(edge) = resize {
        let scaled = image.resize(edge, edge, FilterType::Lanczos3);
        let mut output = Cursor::new(Vec::new());
        if format == ImageFormat::Jpeg {
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut output, 85)
                .encode_image(&scaled.to_rgb8())
                .map_err(|_| CoverFailure::InvalidImage)?;
        } else {
            // 透明度保留为 PNG；已逐帧校验的 GIF/WebP 动图缩略图使用首帧。
            scaled
                .write_to(&mut output, ImageFormat::Png)
                .map_err(|_| CoverFailure::InvalidImage)?;
        }
        let bytes = output.into_inner();
        if bytes.len() > MAX_COVER_BYTES {
            return Err(CoverFailure::InvalidImage);
        }
        (
            Bytes::from(bytes),
            if format == ImageFormat::Jpeg {
                "image/jpeg"
            } else {
                "image/png"
            },
        )
    } else {
        (data, content_type(format).expect("已检查支持的格式"))
    };
    let etag = if origin == ImageOrigin::Placeholder {
        None
    } else if origin == ImageOrigin::Uploaded && resize.is_none() {
        uploaded_id
            .map(|id| format!("\"{id}\""))
            .or_else(|| Some(etag(&data)))
    } else {
        Some(etag(&data))
    };
    Ok(CoverImage {
        data,
        content_type: mime,
        etag,
        last_modified: if origin == ImageOrigin::Placeholder {
            None
        } else {
            last_modified
        },
        origin,
    })
}

pub(crate) fn timestamp_ms(time: SystemTime) -> Option<u64> {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|v| u64::try_from(v.as_millis()).ok())
}
pub(crate) fn from_timestamp_ms(time: u64) -> Option<SystemTime> {
    // HTTP 日期只支持到 9999 年；畸形数据库或缓存时间不能让响应格式化 panic。
    if time > 253_402_300_799_999 {
        return None;
    }
    UNIX_EPOCH.checked_add(Duration::from_millis(time))
}

fn paint_rect(image: &mut RgbaImage, bounds: (u32, u32, u32, u32), color: Rgba<u8>) {
    let (left, top, right, bottom) = bounds;
    for y in top..bottom {
        for x in left..right {
            image.put_pixel(x, y, color);
        }
    }
}

fn encode_png(image: RgbaImage) -> Bytes {
    let mut output = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(image)
        .write_to(&mut output, ImageFormat::Png)
        .expect("内存 PNG 编码有效");
    output.into_inner().into()
}

pub(crate) fn placeholder_bytes() -> Bytes {
    static IMAGE: OnceLock<Bytes> = OnceLock::new();
    IMAGE
        .get_or_init(|| {
            let mut image = RgbaImage::from_pixel(256, 256, Rgba([241, 245, 249, 255]));
            let ink = Rgba([100, 116, 139, 255]);
            for rect in [(98, 64, 114, 174), (174, 52, 190, 160), (100, 52, 190, 76)] {
                paint_rect(&mut image, rect, ink);
            }
            for (cx, cy) in [(84_i32, 178_i32), (160, 164)] {
                for y in -22..=22 {
                    for x in -30..=30 {
                        if x * x * 22 * 22 + y * y * 30 * 30 <= 30 * 30 * 22 * 22 {
                            image.put_pixel((cx + x) as u32, (cy + y) as u32, ink);
                        }
                    }
                }
            }
            encode_png(image)
        })
        .clone()
}

pub(crate) fn board_bytes() -> Bytes {
    static IMAGE: OnceLock<Bytes> = OnceLock::new();
    IMAGE
        .get_or_init(|| {
            let mut image = RgbaImage::from_pixel(256, 256, Rgba([239, 246, 255, 255]));
            for (rect, color) in [
                ((48, 140, 88, 200), [96, 165, 250, 255]),
                ((108, 96, 148, 200), [59, 130, 246, 255]),
                ((168, 52, 208, 200), [37, 99, 235, 255]),
            ] {
                paint_rect(&mut image, rect, Rgba(color));
            }
            encode_png(image)
        })
        .clone()
}

pub(crate) fn placeholder(size: Option<u32>) -> CoverImage {
    prepare_image(
        placeholder_bytes(),
        ImageOrigin::Placeholder,
        size,
        None,
        None,
    )
    .expect("内置占位图有效")
}
