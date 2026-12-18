use std::io::Cursor;

use axum::{
    http::{StatusCode, header},
    response::Response,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures_util::stream;
use lxsc_plugin_sdk::deliver_cover;
use lxsc_proto::host::{
    CoverPrepareRequest, CoverTarget, PLAYLIST_COVER_MAX_BYTES, PlaylistsCoverPutRequest,
};
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::{
    common::{Call, FnError, FnResult, protect, success},
    ids::{Resource, valid_guid},
};

pub fn cover_id(kind: &str, guid: &str, server_id: &str, metadata: &impl Serialize) -> String {
    let mut hash = Sha256::new();
    hash.update(format!("v1\0{kind}\0{guid}\0{server_id}\0"));
    hash.update(serde_json::to_vec(metadata).unwrap_or_default());
    format!("{kind}_{guid}_v1-{}", hex::encode(&hash.finalize()[..6]))
}

fn parse_cover(id: &str) -> FnResult<(&str, &str)> {
    let (kind, tail) = id.split_once('_').ok_or_else(FnError::not_found)?;
    let (guid, version) = tail
        .split_once('_')
        .map_or((tail, None), |(guid, version)| (guid, Some(version)));
    if !valid_guid(guid) || !matches!(kind, "track" | "playlist" | "album" | "artist" | "board") {
        return Err(FnError::not_found());
    }
    if let Some(version) = version {
        let valid = version.strip_prefix("v1-").is_some_and(|value| {
            value.len() == 12
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        });
        if !valid {
            return Err(FnError::not_found());
        }
    }
    Ok((kind, guid))
}

fn edge(size: &str) -> u32 {
    match size.parse::<u32>() {
        Ok(64..=120) => 120,
        Ok(121..=160) => 160,
        _ => 640,
    }
}

pub async fn get(call: &Call) -> FnResult<Response> {
    let id = call.query("coverId");
    let target = if valid_guid(id) {
        let Resource::Cover { id } = call.resolve(id, "cover").await? else {
            unreachable!()
        };
        CoverTarget::Cover { cover_id: id }
    } else {
        let (kind, guid) = parse_cover(id)?;
        match kind {
            "track" => CoverTarget::Track {
                track_id: call.track_access(guid).await?.id,
            },
            "playlist" => CoverTarget::Playlist {
                playlist_id: call.playlist_access(guid, false).await?.id,
            },
            "album" => {
                let Resource::Album { album } = call.resolve(guid, kind).await? else {
                    unreachable!()
                };
                CoverTarget::Album { album }
            }
            "artist" => {
                let Resource::Artist { artist } = call.resolve(guid, kind).await? else {
                    unreachable!()
                };
                CoverTarget::Artist { artist }
            }
            "board" => {
                let Resource::Board { id } = call.resolve(guid, kind).await? else {
                    unreachable!()
                };
                CoverTarget::Board { board_id: id }
            }
            _ => return Err(FnError::not_found()),
        }
    };
    let prepared = call
        .host
        .cover_prepare(&CoverPrepareRequest {
            user_id: call.user().id,
            target,
            size: Some(edge(call.query("size"))),
        })
        .await
        .map_err(|error| FnError::from(error).read())?;
    let mut response = deliver_cover(&prepared.ticket)?;
    protect(&mut response);
    Ok(response)
}

fn validate_picture(data: &[u8]) -> FnResult<&'static str> {
    if data.is_empty() || data.len() > PLAYLIST_COVER_MAX_BYTES {
        return Err(FnError::bad_request("封面上传无效或超过 5 MiB"));
    }
    let format = image::guess_format(data).map_err(|_| {
        FnError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "只支持 JPEG 或 PNG 封面",
        )
    })?;
    let content_type = match format {
        image::ImageFormat::Png => "image/png",
        image::ImageFormat::Jpeg => "image/jpeg",
        _ => {
            return Err(FnError::new(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "请将封面转换为 JPEG 或 PNG 后上传",
            ));
        }
    };
    let dimensions = image::ImageReader::with_format(Cursor::new(data), format)
        .into_dimensions()
        .map_err(|_| FnError::bad_request("封面图片不完整"))?;
    if dimensions.0 == 0
        || dimensions.1 == 0
        || u64::from(dimensions.0) * u64::from(dimensions.1) > 16_000_000
    {
        return Err(FnError::bad_request("封面尺寸无效或过大"));
    }
    let mut reader = image::ImageReader::with_format(Cursor::new(data), format);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    reader
        .decode()
        .map_err(|_| FnError::bad_request("封面图片不完整或解码超出上限"))?;
    Ok(content_type)
}

async fn upload_bytes(call: &Call) -> FnResult<Vec<u8>> {
    let content_type = call
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let essence = content_type
        .parse::<mime::Mime>()
        .map_err(|_| FnError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "封面上传类型无效"))?;
    if essence.essence_str() == "multipart/form-data" {
        let boundary = multer::parse_boundary(content_type)
            .map_err(|_| FnError::bad_request("封面上传表单无效"))?;
        let bytes = call.body.clone();
        let mut form = multer::Multipart::new(
            stream::once(async move { Ok::<_, std::io::Error>(bytes) }),
            boundary,
        );
        let mut picture = None;
        while let Some(field) = form
            .next_field()
            .await
            .map_err(|_| FnError::bad_request("封面上传表单不完整"))?
        {
            if field.file_name().is_some() || field.name() == Some("file") {
                if field.name() != Some("file") || field.file_name().is_none() || picture.is_some()
                {
                    return Err(FnError::bad_request("请上传一张封面图片"));
                }
                picture = Some(
                    field
                        .bytes()
                        .await
                        .map_err(|_| FnError::bad_request("封面上传无效"))?
                        .to_vec(),
                );
            }
        }
        picture.ok_or_else(|| FnError::bad_request("缺少封面图片"))
    } else if matches!(essence.essence_str(), "image/png" | "image/jpeg") {
        Ok(call.body.to_vec())
    } else {
        Err(FnError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "封面必须以图片或表单上传",
        ))
    }
}

pub async fn upload(call: &Call) -> FnResult<Response> {
    let bytes = upload_bytes(call).await?;
    let (content_type, bytes) = tokio::task::spawn_blocking(move || {
        let content_type = validate_picture(&bytes)?;
        Ok::<_, FnError>((content_type, bytes))
    })
    .await
    .map_err(|_| FnError::new(StatusCode::INTERNAL_SERVER_ERROR, "封面校验失败"))??;
    call.recheck().await?;
    let uploaded = call
        .host
        .playlists_cover_put(&PlaylistsCoverPutRequest {
            user_id: call.user().id,
            content_type: content_type.into(),
            data_b64: STANDARD.encode(bytes),
        })
        .await?;
    // 宿主 coverId 是不透明字符串；客户端只看到可持久反解的飞牛 GUID。
    let resource = Resource::Cover {
        id: uploaded.cover_id,
    };
    call.register(vec![resource.clone()]).await?;
    Ok(success(json!({"coverId":resource.guid()})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 封面版本不改变资源_guid_且严格验证版本串() {
        let guid = "0123456789abcdef0123456789abcdef";
        let first = cover_id("track", guid, guid, &"地址一");
        let next = cover_id("track", guid, guid, &"地址二");
        assert_ne!(first, next);
        assert_eq!(parse_cover(&first).unwrap(), ("track", guid));
        assert_eq!(
            parse_cover(&format!("track_{guid}")).unwrap(),
            ("track", guid)
        );
        for tail in [
            "v0-0123456789ab",
            "v1-0123456789AB",
            "v1-short",
            "v1-0123456789ab_extra",
        ] {
            assert!(parse_cover(&format!("track_{guid}_{tail}")).is_err());
        }
    }

    #[test]
    fn 封面尺寸按官方三档归一() {
        for (size, expected) in [
            ("", 640),
            ("1", 640),
            ("64", 120),
            ("120", 120),
            ("121", 160),
            ("160", 160),
            ("161", 640),
            ("5000", 640),
        ] {
            assert_eq!(edge(size), expected);
        }
    }

    #[test]
    fn 伪造图片签名和非图片正文不能上传() {
        for data in [
            b"<svg>bad</svg>".as_slice(),
            b"{\"error\":true}",
            b"\x89PNG\r\n\x1a\n",
        ] {
            assert!(validate_picture(data).is_err());
        }
    }
}
