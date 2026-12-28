//! musicSdk 的扁平 JSON 与协议公共类型之间的无状态转换。

use std::collections::HashSet;

use chrono::{DateTime, NaiveDate};
use lxsc_jsrt::{JsError, JsException};
use lxsc_plugin_sdk::{
    PluginResult,
    proto::{
        AlbumRef, ArtistRef, ErrorCode, Lyrics, Page, PicResponse, PluginError, Quality, Track,
        TrackAlbum, TrackArtist, platform::*, validate_track_key,
    },
};
use serde_json::{Value, json};

pub(crate) fn text(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Number(value) => value.to_string(),
        Value::Bool(value) => value.to_string(),
        _ => String::new(),
    }
}

pub(crate) fn field(value: &Value, names: &[&str]) -> Option<String> {
    names.iter().find_map(|name| {
        let value = text(&value[*name]).trim().to_owned();
        (!value.is_empty() && value != "null" && value != "undefined").then_some(value)
    })
}

pub(crate) fn identifier(value: &Value, names: &[&str]) -> Option<String> {
    names
        .iter()
        .find_map(|name| field(value, &[*name]).filter(|value| value != "0"))
}

pub(crate) fn count(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.trim().parse().ok())
}

fn first_count(value: &Value, names: &[&str]) -> Option<u64> {
    names.iter().find_map(|name| count(&value[*name]))
}

pub(crate) fn valid_url(value: &str) -> bool {
    value.len() <= 2048
        && !value.contains("undefined")
        && url::Url::parse(value).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https") && url.has_host() && url.port() != Some(0)
        })
}

fn image(value: &Value, names: &[&str]) -> Option<String> {
    field(value, names).filter(|value| valid_url(value))
}

/// 对齐 Go 的 _interval 优先规则及 60 进制整数解析；异常、负数和溢出都是未知时长。
pub(crate) fn duration(value: &Value) -> u64 {
    if let Some(seconds) = value["_interval"]
        .as_f64()
        .filter(|v| v.is_finite() && *v > 0.0)
    {
        return (seconds.trunc() as u64).checked_mul(1000).unwrap_or(0);
    }
    let interval = text(&value["interval"]);
    interval
        .split(':')
        .try_fold(0_u64, |seconds, part| {
            seconds
                .checked_mul(60)?
                .checked_add(part.trim().parse::<u64>().ok()?)
        })
        .and_then(|seconds| seconds.checked_mul(1000))
        .unwrap_or(0)
}

pub(crate) fn qualities(value: &Value) -> Vec<Quality> {
    let mut names = value["types"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|value| field(value, &["type"]))
        .collect::<Vec<_>>();
    if names.is_empty()
        && let Some(types) = value["_types"].as_object()
    {
        names.extend(types.keys().cloned());
    }
    let mut seen = HashSet::new();
    let mut result = names
        .into_iter()
        .filter_map(|value| serde_json::from_value::<Quality>(Value::String(value)).ok())
        .filter(|value| seen.insert(*value))
        .collect::<Vec<_>>();
    result.sort_by_key(|value| value.rank());
    result
}

pub(crate) fn track(platform: &str, value: &Value) -> Option<Track> {
    value.as_object()?;
    if field(value, &["source"]).is_some_and(|source| source != platform) {
        return None;
    }
    let mut key = text(&value["songmid"]);
    if platform == "kg" {
        let hash = text(&value["hash"]);
        if !hash.is_empty() {
            key = hash.to_uppercase();
        }
    }
    if key == "0" || !validate_track_key(&key) {
        return None;
    }
    let name = field(value, &["name"])?;
    let singer = field(value, &["singer"]).unwrap_or_default();
    let singer_id = identifier(value, &["singerId", "artistId", "singerMid", "artistMid"]);
    let mut artists = singer
        .split(['、', '/', '&', ',', '，'])
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(|name| TrackArtist {
            name: name.into(),
            id: None,
        })
        .collect::<Vec<_>>();
    if artists.is_empty() {
        artists.push(TrackArtist {
            name: "未知歌手".into(),
            id: None,
        });
    }
    // musicInfo 中的 singerId 只对应第一位歌手，不能把它复制给全部歌手。
    artists[0].id = singer_id;
    let album = field(value, &["albumName"]).map(|name| TrackAlbum {
        name,
        id: identifier(value, &["albumId"]),
    });
    Some(Track {
        id: None,
        platform: platform.into(),
        key,
        name,
        artists,
        album,
        duration_ms: duration(value),
        cover: image(value, &["img", "picUrl"]),
        qualities: qualities(value),
        // 不补 meta/id、不改 songmid/hash 的原始类型；宿主和音源消费同一份扁平对象。
        extra: Some(value.clone()),
    })
}

pub(crate) fn list(value: &Value) -> PluginResult<&Vec<Value>> {
    value["list"]
        .as_array()
        .ok_or_else(|| upstream("平台没有返回有效的 list 数组"))
}

pub(crate) fn total(value: &Value) -> PluginResult<Option<u64>> {
    let Some(total) = value.get("total").filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    count(total)
        .map(Some)
        .ok_or_else(|| upstream("平台返回了无效的总数"))
}

pub(crate) fn page_size(value: &Value) -> PluginResult<u32> {
    count(&value["limit"])
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| upstream("平台没有返回有效的分页容量"))
}

pub(crate) fn page<T>(
    items: Vec<T>,
    value: &Value,
    page: u32,
    limit: u32,
) -> PluginResult<Page<T>> {
    let total = total(value)?;
    // 搜索桥接层可能已去重或过滤无效条目。总数未知时按过滤前的页长判断。
    let raw_len = (list(value)?.len() as u64).max(value["rawCount"].as_u64().unwrap_or_default());
    let has_more = limit > 0
        && total.map_or(raw_len >= u64::from(limit), |total| {
            u64::from(page) * u64::from(limit) < total
        });
    Ok(Page {
        items,
        total,
        has_more,
    })
}

pub(crate) fn tracks(platform: &str, value: &Value) -> PluginResult<Vec<Track>> {
    let mut seen = HashSet::new();
    Ok(list(value)?
        .iter()
        .filter_map(|value| track(platform, value))
        .filter(|track| seen.insert(track.key.clone()))
        .collect())
}

pub(crate) fn boards(value: &Value, platform: &str) -> PluginResult<BoardsResponse> {
    let mut seen = HashSet::new();
    let items = list(value)?
        .iter()
        .filter_map(|item| {
            let id = identifier(item, &["bangid", "bangId", "id"])?;
            let id = id
                .strip_prefix(&format!("{platform}__"))
                .unwrap_or(&id)
                .trim()
                .to_owned();
            let name = field(item, &["name"])?;
            (!id.is_empty() && id != "0" && seen.insert(id.clone()))
                .then_some(BoardRef { id, name })
        })
        .collect();
    Ok(BoardsResponse { items })
}

pub(crate) fn artist(platform: &str, value: &Value) -> Option<ArtistRef> {
    Some(ArtistRef {
        platform: platform.into(),
        id: identifier(value, &["id", "mid"]),
        name: field(value, &["name", "singerName"])?,
        avatar: image(value, &["avatar", "picUrl", "img"]),
        album_count: first_count(value, &["albumSize", "albumNum"]),
    })
}

pub(crate) fn artist_detail(
    platform: &str,
    value: &Value,
    fallback: ArtistRef,
) -> PluginResult<ArtistResponse> {
    if value.is_null() {
        return Err(not_found("找不到歌手"));
    }
    let object = value
        .as_object()
        .ok_or_else(|| upstream("歌手详情不是对象"))?;
    if object.is_empty() {
        return Err(upstream("歌手详情为空对象"));
    }
    let mut artist = artist(platform, value).unwrap_or_else(|| fallback.clone());
    if let Some(nested) = artist_ref_nested(platform, &value["info"]) {
        artist.name = nested.name;
        artist.id = nested.id.or(artist.id);
        artist.avatar = nested.avatar.or(artist.avatar);
    }
    artist.id = artist.id.or(fallback.id);
    artist.avatar = artist.avatar.or(fallback.avatar);
    artist.album_count = artist
        .album_count
        .or_else(|| count(&value["count"]["album"]))
        .or(fallback.album_count);
    Ok(ArtistResponse {
        artist,
        description: field(value, &["description", "desc"])
            .or_else(|| field(&value["info"], &["desc"])),
        track_count: count(&value["musicSize"]).or_else(|| count(&value["count"]["music"])),
    })
}

fn artist_ref_nested(platform: &str, value: &Value) -> Option<ArtistRef> {
    artist(platform, value)
}

pub(crate) fn publish_time(value: &Value) -> Option<i64> {
    if let Some(number) = value.as_i64() {
        return (number > 0).then_some(number);
    }
    let text = value.as_str()?.trim();
    if let Ok(number) = text.parse::<i64>() {
        return (number > 0).then_some(number);
    }
    if let Ok(date) = DateTime::parse_from_rfc3339(text) {
        return Some(date.timestamp_millis());
    }
    ["%Y-%m-%d", "%Y/%m/%d", "%Y.%m.%d"]
        .iter()
        .find_map(|format| NaiveDate::parse_from_str(text, format).ok())
        .and_then(|date| date.and_hms_opt(0, 0, 0))
        .map(|date| date.and_utc().timestamp_millis())
}

pub(crate) fn album(
    platform: &str,
    value: &Value,
    fallback: Option<&ArtistRef>,
) -> Option<AlbumRef> {
    let nested = &value["info"];
    Some(AlbumRef {
        platform: platform.into(),
        id: if platform == "tx" {
            identifier(value, &["mid", "id"])
        } else {
            identifier(value, &["id"])
        },
        name: field(nested, &["name"]).or_else(|| field(value, &["name"]))?,
        artist: field(nested, &["author"])
            .or_else(|| field(value, &["artistName", "singer", "artist"]))
            .or_else(|| fallback.map(|artist| artist.name.clone()))
            .unwrap_or_default(),
        artist_id: identifier(value, &["artistId"])
            .or_else(|| fallback.and_then(|artist| artist.id.clone())),
        cover: image(nested, &["img"]).or_else(|| image(value, &["img", "picUrl"])),
        publish_time: publish_time(&nested["publishTime"])
            .or_else(|| publish_time(&value["publishTime"])),
        track_count: first_count(value, &["total", "count", "size"]),
    })
}

pub(crate) fn songlist_info(value: &Value) -> PluginResult<SonglistInfo> {
    let info = &value["info"];
    if info.is_null() {
        return Err(not_found("找不到歌单"));
    }
    info.as_object()
        .ok_or_else(|| upstream("歌单 info 不是对象"))?;
    Ok(SonglistInfo {
        name: field(info, &["name"]).ok_or_else(|| not_found("歌单没有名称"))?,
        cover: image(info, &["img", "cover"]),
        author: field(info, &["author"]),
        description: field(info, &["desc", "description"]),
    })
}

fn play_count(value: &Value) -> Option<u64> {
    if let Some(value) = count(value) {
        return Some(value);
    }
    let text = value.as_str()?.trim();
    let (text, multiplier) = if let Some(text) = text.strip_suffix('亿') {
        (text, 100_000_000.0)
    } else if let Some(text) = text.strip_suffix('万') {
        (text, 10_000.0)
    } else {
        (text, 1.0)
    };
    text.parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && *value >= 0.0)
        .map(|value| (value * multiplier) as u64)
}

pub(crate) fn songlist_summary(value: &Value) -> Option<SonglistSummary> {
    Some(SonglistSummary {
        id: identifier(value, &["id"])?,
        name: field(value, &["name"])?,
        cover: image(value, &["img", "cover"]),
        author: field(value, &["author"]),
        description: field(value, &["desc", "description"]),
        play_count: play_count(&value["play_count"]).or_else(|| play_count(&value["playCount"])),
    })
}

pub(crate) fn music_info(track: &Track) -> PluginResult<Value> {
    if let Some(extra) = &track.extra {
        if extra.is_object() {
            return Ok(extra.clone());
        }
        if !extra.is_null() {
            return Err(upstream("曲目的 extra 不是扁平 musicInfo 对象"));
        }
    }
    let mut info = json!({
        "source": track.platform,
        "songmid": track.key,
        "name": track.name,
        "singer": track.artists.iter().map(|artist| artist.name.as_str()).collect::<Vec<_>>().join("、"),
        "singerId": track.artists.first().and_then(|artist| artist.id.as_deref()).unwrap_or(""),
        "albumName": track.album.as_ref().map(|album| album.name.as_str()).unwrap_or(""),
        "albumId": track.album.as_ref().and_then(|album| album.id.as_deref()).unwrap_or(""),
        "img": track.cover,
        "interval": track.duration_ms / 1000,
        "_interval": track.duration_ms / 1000,
        "types": track.qualities.iter().map(|quality| json!({"type":quality.as_str()})).collect::<Vec<_>>(),
    });
    if track.platform == "kg" {
        info["hash"] = track.key.clone().into();
    }
    if track.platform == "mg" {
        info["copyrightId"] = track.key.clone().into();
    }
    Ok(info)
}

pub(crate) fn lyrics(value: Value) -> PluginResult<Lyrics> {
    if value.is_null() {
        return Err(not_found("找不到歌词"));
    }
    value.as_object().ok_or_else(|| upstream("歌词不是对象"))?;
    for name in ["lyric", "tlyric", "rlyric", "lxlyric"] {
        if value
            .get(name)
            .is_some_and(|value| !value.is_null() && !value.is_string())
        {
            return Err(upstream("歌词字段不是字符串"));
        }
    }
    let optional = |name: &str| {
        value[name]
            .as_str()
            .filter(|value| !value.trim().is_empty())
            .map(str::to_owned)
    };
    let output = Lyrics {
        lyric: value["lyric"].as_str().unwrap_or_default().into(),
        tlyric: optional("tlyric"),
        rlyric: optional("rlyric"),
        lxlyric: optional("lxlyric"),
    };
    if output.lyric.trim().is_empty()
        && output
            .lxlyric
            .as_deref()
            .is_none_or(|value| value.trim().is_empty())
    {
        return Err(not_found("歌词为空"));
    }
    output.validate().map_err(|_| upstream("歌词格式无效"))?;
    Ok(output)
}

pub(crate) fn pic(value: Value) -> PluginResult<PicResponse> {
    if value.is_null() || value.as_str() == Some("") {
        return Err(not_found("找不到封面"));
    }
    let url = value
        .as_str()
        .filter(|url| valid_url(url))
        .ok_or_else(|| upstream("封面地址无效"))?;
    Ok(PicResponse { url: url.into() })
}

pub(crate) fn map_error(error: JsError) -> PluginError {
    match error {
        JsError::Busy => PluginError::new(ErrorCode::Busy, "JS 调用与排队额度已满"),
        JsError::Timeout | JsError::Cancelled => {
            PluginError::new(ErrorCode::Timeout, "平台调用超过截止时间或已取消")
        }
        JsError::Exception(exception) => classify_exception(exception),
        _ => upstream("平台 JS 环境运行失败"),
    }
}

fn classify_exception(error: JsException) -> PluginError {
    let code = error.code.as_deref().unwrap_or_default().to_uppercase();
    let message = error.message.to_lowercase();
    let code = match code.as_str() {
        "UNSUPPORTED" | "EUNSUPPORTED" => ErrorCode::Unsupported,
        "NOT_FOUND" | "ENOTFOUNDTRACK" => ErrorCode::NotFound,
        "RATE_LIMITED" | "ERATELIMIT" | "429" => ErrorCode::RateLimited,
        "ETIMEDOUT" | "ESOCKETTIMEDOUT" | "TIMEOUT" => ErrorCode::Timeout,
        "EBUSY" | "BUSY" => ErrorCode::Busy,
        "ENOTFOUND" | "EAI_AGAIN" | "ECONNRESET" | "ECONNREFUSED" => ErrorCode::Upstream,
        _ if message.contains("sdk method not") => ErrorCode::Unsupported,
        _ if message.contains("歌词获取失败")
            || message.contains("歌词为空")
            || message.contains("not found") && !message.contains("enotfound") =>
        {
            ErrorCode::NotFound
        }
        _ if message.contains("请求超时") || message.contains("timeout") => ErrorCode::Timeout,
        _ => ErrorCode::Upstream,
    };
    let mut result = PluginError::new(
        code.clone(),
        format!(
            "平台调用失败：{}",
            error.message.chars().take(1000).collect::<String>()
        ),
    );
    if code == ErrorCode::RateLimited {
        result.retry_after_ms = error
            .retry_after
            .filter(|value| *value > 0)
            .map(|value| (value as u64).saturating_mul(1000));
    }
    result
}

pub(crate) fn upstream(message: &str) -> PluginError {
    PluginError::new(ErrorCode::Upstream, message)
}
pub(crate) fn not_found(message: &str) -> PluginError {
    PluginError::new(ErrorCode::NotFound, message)
}
