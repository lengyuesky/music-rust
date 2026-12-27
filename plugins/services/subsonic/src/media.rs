use lxsc_plugin_sdk::{deliver_audio, deliver_cover};
use lxsc_proto::{Quality, host::*};

use crate::{
    RequestContext,
    ids::{Reference, remote_id, track_id},
    objects::quality_meta,
    response::{ApiError, ApiResult},
};

pub(crate) async fn handle(
    ctx: &mut RequestContext,
    endpoint: &str,
) -> ApiResult<axum::response::Response> {
    let id = ctx.params.require("id")?;
    if endpoint == "getCoverArt" {
        let target = if id.starts_with("tr-") {
            track_id(&id)?;
            CoverTarget::Track { track_id: id }
        } else if id.starts_with("ar-") || id.starts_with("al-") {
            match ctx.ids.resolve(&ctx.host, &id).await? {
                Reference::Artist { artist } => CoverTarget::Artist { artist },
                Reference::Album { album } => CoverTarget::Album { album },
            }
        } else if id.starts_with("pl-") {
            CoverTarget::Playlist { playlist_id: id }
        } else if id.starts_with("lb-") {
            remote_id(&id, "lb-")?;
            CoverTarget::Board { board_id: id }
        } else if id.starts_with("sl-") {
            let (platform, key) = remote_id(&id, "sl-")?;
            let playlist = ctx
                .host
                .catalog_songlist(&CatalogSonglistRequest {
                    platform: platform.into(),
                    id: key.into(),
                    page: 1,
                })
                .await?;
            let track = playlist
                .page
                .items
                .first()
                .ok_or_else(ApiError::not_found)?;
            CoverTarget::Track {
                track_id: track.host_id(),
            }
        } else if let Some(id) = id.strip_prefix("cover-").or_else(|| id.strip_prefix("cv-")) {
            if id.is_empty() || id.len() > 256 {
                return Err(ApiError::not_found());
            }
            CoverTarget::Cover {
                cover_id: id.into(),
            }
        } else if id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            CoverTarget::Cover { cover_id: id }
        } else {
            return Err(ApiError::not_found());
        };
        let size = match ctx.params.get("size") {
            // 空参数沿用 300，省略和显式 0 都向宿主请求原图。
            "" => ctx.params.has("size").then_some(300),
            value => {
                let edge = value
                    .parse::<u32>()
                    .map_err(|_| ApiError::invalid("参数 size 必须是非负整数"))?;
                (edge > 0).then_some(edge.min(4096))
            }
        };
        let ticket = ctx
            .host
            .cover_prepare(&CoverPrepareRequest {
                user_id: ctx.user.id,
                target,
                size,
            })
            .await?
            .ticket;
        return deliver_cover(&ticket).map_err(ApiError::from);
    }
    track_id(&id)?;
    let download = endpoint == "download";
    let quality = quality(ctx)?;
    let delivery = if ctx.params.boolean("proxy")? == Some(true) {
        DeliveryPreference::Proxy
    } else {
        DeliveryPreference::Auto
    };
    let prepared = ctx
        .host
        .playback_prepare(&PlaybackPrepareRequest {
            user_id: ctx.user.id,
            track_id: id,
            quality,
            delivery,
            purpose: if download {
                PlaybackPurpose::Download
            } else {
                PlaybackPurpose::Stream
            },
            // HEAD 只是播放器预检，与下载一样不能记为播放尝试。
            record: !download && ctx.method != axum::http::Method::HEAD,
            client: PlaybackClient {
                name: ctx.client()?,
                session: ctx
                    .params
                    .optional("session")
                    .filter(|session| !session.is_empty()),
            },
            if_range: None,
        })
        .await?;
    let disposition = download.then(|| {
        disposition(
            &prepared.track.name,
            &prepared.media.content_type,
            prepared.media.quality,
        )
    });
    deliver_audio(&prepared.ticket, disposition.as_deref()).map_err(ApiError::from)
}

fn quality(ctx: &RequestContext) -> ApiResult<Option<Quality>> {
    let explicit = ctx.params.get("quality");
    let mut selected = if explicit.is_empty() {
        ctx.user.quality
    } else {
        serde_json::from_value(serde_json::Value::String(explicit.to_ascii_lowercase()))
            .map_err(|_| ApiError::invalid("不支持此音质"))?
    };
    let mut constrained = !explicit.is_empty();
    let format = ctx.params.get("format").to_ascii_lowercase();
    if format == "mp3" && selected.rank() > 3 {
        selected = Quality::K320;
        constrained = true;
    }
    if matches!(format.as_str(), "flac" | "hires" | "flac24bit") {
        selected = if format == "flac" {
            Quality::Flac
        } else {
            Quality::Flac24bit
        };
        constrained = true;
    }
    if !ctx.params.get("maxBitRate").is_empty() {
        let rate = ctx
            .params
            .get("maxBitRate")
            .parse::<u32>()
            .map_err(|_| ApiError::invalid("maxBitRate 必须是非负整数"))?;
        if rate > 0 {
            let limit = if rate <= 128 {
                Quality::K128
            } else if rate <= 192 {
                Quality::K192
            } else if rate <= 320 {
                Quality::K320
            } else {
                selected
            };
            if selected.rank() > limit.rank() {
                selected = limit;
            }
            constrained = true;
        }
    }
    Ok(constrained.then_some(selected))
}

fn disposition(title: &str, content_type: &str, quality: Quality) -> String {
    let suffix = match content_type.split(';').next().unwrap_or_default() {
        "audio/mp4" | "audio/x-m4a" => "m4a",
        "audio/ogg" => "ogg",
        "audio/aac" => "aac",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/flac" | "audio/x-flac" => "flac",
        "audio/mpeg" => "mp3",
        _ => quality_meta(quality).1,
    };
    let safe = title
        .chars()
        .filter(|ch| !ch.is_control())
        .map(|ch| {
            if matches!(
                ch,
                '/' | '\\' | ':' | '"' | ';' | '<' | '>' | '|' | '?' | '*'
            ) {
                '_'
            } else {
                ch
            }
        })
        .take(80)
        .collect::<String>();
    let safe = safe.trim().trim_matches('.');
    let safe = if safe.is_empty() { "track" } else { safe };
    let filename = format!("{safe}.{suffix}");
    let ascii = safe
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | ' ') {
                ch
            } else {
                '_'
            }
        })
        .collect::<String>();
    let ascii = if ascii.trim_matches('_').is_empty() {
        "track"
    } else {
        ascii.as_str()
    };
    // RFC 5987 仅保留未保留 ASCII 字符；绝不拼接原始换行、引号或路径段。
    let encoded = filename
        .as_bytes()
        .iter()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
                char::from(*byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect::<String>();
    format!("attachment; filename=\"{ascii}.{suffix}\"; filename*=UTF-8''{encoded}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 下载文件名过滤路径与响应头注入() {
        let header = disposition("../中文\r\n\";file/音乐\\.mp3", "audio/mpeg", Quality::K320);
        assert!(header.starts_with("attachment; filename=\""));
        assert!(header.contains("filename*=UTF-8''"));
        assert!(!header.contains('\r') && !header.contains('\n'));
        assert!(header.contains("%E4%B8%AD%E6%96%87"));
        assert!(!header.contains("../") && !header.contains('\\'));
    }
}
