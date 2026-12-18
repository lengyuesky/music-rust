use std::time::{Duration, Instant};

use axum::{
    body::Body,
    http::{HeaderMap, Method, StatusCode, header},
    response::Response,
};
use lxsc_plugin_sdk::deliver_audio;
use lxsc_proto::host::*;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::common::{Call, FnError, FnResult, protect, success};

fn stream_guid(call: &Call) -> &str {
    if !call.query("guid").is_empty() {
        call.query("guid")
    } else {
        call.path
            .strip_prefix("/music/api/v1/track/stream/")
            .unwrap_or_default()
    }
}

fn prepare(
    call: &Call,
    id: String,
    download: bool,
    if_range: Option<String>,
) -> PlaybackPrepareRequest {
    PlaybackPrepareRequest {
        user_id: call.user().id,
        track_id: id,
        quality: None,
        delivery: if download && if_range.is_some() {
            DeliveryPreference::Proxy
        } else {
            DeliveryPreference::Auto
        },
        purpose: if download {
            PlaybackPurpose::Download
        } else {
            PlaybackPurpose::Stream
        },
        record: !download && call.method != Method::HEAD,
        client: PlaybackClient {
            name: "飞牛音乐".into(),
            session: Some(call.session().playback_id.clone()),
        },
        if_range,
    }
}

pub async fn stream(call: &Call) -> FnResult<Response> {
    let access = call.track_access(stream_guid(call)).await?;
    let prepared = call
        .host
        .playback_prepare(&prepare(call, access.id, false, None))
        .await
        .map_err(FnError::playback)?;
    let mut response = deliver_audio(&prepared.ticket, None)?;
    protect(&mut response);
    Ok(response)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resume {
    media: PlaybackMedia,
    validator: String,
    expires: Instant,
    ambiguous: bool,
}

#[derive(Clone, Copy)]
struct ByteRange {
    start: u64,
    end: Option<u64>,
}

fn single_header<'a>(headers: &'a HeaderMap, name: &str) -> FnResult<Option<&'a str>> {
    let mut values = headers.get_all(name).iter();
    let value = values.next();
    if values.next().is_some() {
        return Err(range_failure());
    }
    value
        .map(|value| value.to_str().map_err(|_| range_failure()))
        .transpose()
}

fn range_failure() -> FnError {
    FnError::new(
        StatusCode::RANGE_NOT_SATISFIABLE,
        "下载范围或续传校验条件无效，请重新下载",
    )
}

fn download_range(headers: &HeaderMap) -> FnResult<Option<ByteRange>> {
    let Some(value) = single_header(headers, "range")? else {
        return Ok(None);
    };
    let value = value.strip_prefix("bytes=").ok_or_else(range_failure)?;
    let (start, end) = value.split_once('-').ok_or_else(range_failure)?;
    if start.is_empty()
        || !start.bytes().all(|byte| byte.is_ascii_digit())
        || !end.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(range_failure());
    }
    let start = start.parse().map_err(|_| range_failure())?;
    let end = if end.is_empty() {
        None
    } else {
        Some(end.parse::<u64>().map_err(|_| range_failure())?)
    };
    if end.is_some_and(|end| end < start) {
        return Err(range_failure());
    }
    Ok(Some(ByteRange { start, end }))
}

fn validator(media: &PlaybackMedia) -> String {
    if let Some(value) = &media.etag
        && (2..=1024).contains(&value.len())
        && value.starts_with('"')
        && value.ends_with('"')
        && !value.chars().any(char::is_control)
    {
        return value.clone();
    }
    media
        .last_modified
        .as_ref()
        .filter(|value| value.len() <= 1024 && httpdate::parse_http_date(value).is_ok())
        .cloned()
        .unwrap_or_default()
}

pub fn audio_format(content_type: &str) -> &'static str {
    match content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "audio/wav" | "audio/x-wav" | "audio/wave" => "wav",
        "audio/flac" | "audio/x-flac" => "flac",
        "audio/mpeg" => "mp3",
        "audio/mp4" => "m4a",
        "audio/ogg" => "ogg",
        "audio/aac" => "aac",
        "audio/ape" => "ape",
        "audio/wavpack" => "wv",
        "audio/aiff" => "aiff",
        "audio/basic" => "au",
        _ => "",
    }
}

fn same_representation(expected: &Resume, media: &PlaybackMedia) -> bool {
    let before = &expected.media;
    if before.digest != media.digest
        || before.quality != media.quality
        || audio_format(&before.content_type) != audio_format(&media.content_type)
        || before.length.is_some() && before.length != media.length
    {
        return false;
    }
    if expected.validator.starts_with('"') {
        return media.etag.as_deref() == Some(&expected.validator);
    }
    if !expected.validator.is_empty() {
        return media
            .last_modified
            .as_ref()
            .and_then(|value| httpdate::parse_http_date(value).ok())
            == httpdate::parse_http_date(&expected.validator).ok();
    }
    before == media
}

fn baseline(call: &Call, guid: &str) -> Option<Resume> {
    let key = (call.session_key(), guid.into());
    let mut cache = call.app.downloads.lock().unwrap();
    let value = cache.get(&key)?;
    if value.expires <= Instant::now() {
        cache.remove(&key);
        None
    } else {
        Some(value)
    }
}

fn remember(call: &Call, guid: &str, media: PlaybackMedia) {
    let key = (call.session_key(), guid.into());
    let mut cache = call.app.downloads.lock().unwrap();
    if let Some(mut before) = cache.get(&key)
        && before.expires > Instant::now()
    {
        if !same_representation(&before, &media) {
            before.ambiguous = true;
            cache.insert(key, before);
        }
        return;
    }
    cache.insert(
        key,
        Resume {
            validator: validator(&media),
            media,
            expires: Instant::now() + Duration::from_secs(1800),
            ambiguous: false,
        },
    );
}

fn disposition(title: &str, content_type: &str) -> String {
    let mut name: String = title
        .chars()
        .take(200)
        .map(|ch| {
            if ch.is_control() || matches!(ch, '/' | '\\') {
                '_'
            } else {
                ch
            }
        })
        .collect();
    if name.is_empty() {
        name = "download".into();
    }
    let format = audio_format(content_type);
    if !format.is_empty() {
        name.push('.');
        name.push_str(format);
    }
    let filename = percent_encoding::utf8_percent_encode(&name, percent_encoding::NON_ALPHANUMERIC);
    format!("attachment; filename*=UTF-8''{filename}")
}

pub async fn download(call: &Call) -> FnResult<Response> {
    let guid = call.query("guid");
    let access = call.track_access(guid).await?;
    let range = download_range(&call.headers)?;
    let resumed = range.is_some_and(|range| range.start > 0);
    let before = if resumed {
        let before = baseline(call, guid)
            .filter(|value| !value.ambiguous && !value.validator.is_empty())
            .ok_or_else(range_failure)?;
        if single_header(&call.headers, "if-range")?.is_some_and(|value| value != before.validator)
        {
            return Err(range_failure());
        }
        Some(before)
    } else {
        None
    };
    let if_range = before.as_ref().map(|before| before.validator.clone());
    let prepared = call
        .host
        .playback_prepare(&prepare(call, access.id, true, if_range))
        .await
        .map_err(FnError::playback)?;
    // 票据到这里仍未交付；任何不一致都只丢弃它，不返回 X-Lxsc-Deliver。
    if prepared.media.digest.is_empty() {
        return Err(FnError::upstream("宿主未提供下载资源指纹"));
    }
    if range.is_some_and(|range| {
        prepared
            .media
            .length
            .is_some_and(|length| range.start >= length)
            || range.end.is_some_and(|end| end < range.start)
    }) {
        return Err(range_failure());
    }
    if resumed && prepared.media.delivery != MediaDelivery::Proxy {
        return Err(range_failure());
    }
    if let Some(before) = before {
        let current = baseline(call, guid);
        if current.as_ref() != Some(&before)
            || before.ambiguous
            || !same_representation(&before, &prepared.media)
        {
            return Err(FnError::new(
                StatusCode::PRECONDITION_FAILED,
                "下载文件已改变，请重新下载",
            ));
        }
    } else if call.method != Method::HEAD {
        remember(call, guid, prepared.media.clone());
    }
    let mut response = deliver_audio(
        &prepared.ticket,
        Some(&disposition(
            &access.track.name,
            &prepared.media.content_type,
        )),
    )?;
    protect(&mut response);
    Ok(response)
}

pub fn download_spec(call: &Call, guid: &str, track: &mut Value) {
    let Some(before) = baseline(call, guid).filter(|before| !before.ambiguous) else {
        return;
    };
    let spec = track["audioSpec"]
        .as_object_mut()
        .expect("曲目包含 audioSpec");
    for field in [
        "codec",
        "sampleRate",
        "bitDepth",
        "channel",
        "bitrate",
        "size",
    ] {
        spec.remove(field);
    }
    let format = audio_format(&before.media.content_type);
    if !format.is_empty() {
        spec.insert("format".into(), json!(format));
        spec.insert("path".into(), json!(format!("/online/{guid}.{format}")));
    }
    if let Some(length) = before.media.length {
        spec.insert("size".into(), json!(length));
    }
}

#[derive(Deserialize)]
struct Guid {
    guid: String,
}

pub async fn original(call: &Call, control: bool) -> FnResult<Response> {
    let guid = if call.method == Method::POST {
        call.json::<Guid>()?.guid
    } else {
        call.query("guid").into()
    };
    let track = call.track_access(&guid).await?.track;
    if !control && track.duration_ms == 0 {
        return Err(FnError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "曲目时长未知，请选择原始音质播放",
        ));
    }
    Ok(success(
        json!({"guid":guid,"status":if control { "success" } else { "ready" },"transcoded":false}),
    ))
}

pub async fn playlist(call: &Call) -> FnResult<Response> {
    let guid = call
        .path
        .strip_prefix("/music/api/v1/track/hls/")
        .and_then(|value| value.strip_suffix("/preset.m3u8"))
        .unwrap_or_default();
    let track = call.track_access(guid).await?.track;
    if track.duration_ms == 0 {
        return Err(FnError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "曲目时长未知，请选择原始音质播放",
        ));
    }
    let body = format!(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:{}\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXTINF:{}.{:03},\n{}/music/api/v1/track/stream/{}\n#EXT-X-ENDLIST\n",
        track.duration_ms.div_ceil(1000),
        track.duration_ms / 1000,
        track.duration_ms % 1000,
        call.context.mount,
        guid
    );
    let length = body.len();
    let mut response = Response::new(if call.method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(body)
    });
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        "application/vnd.apple.mpegurl".parse().unwrap(),
    );
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, length.to_string().parse().unwrap());
    protect(&mut response);
    Ok(response)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeleteDownload {
    #[serde(default)]
    download_id: String,
}

pub fn delete_download(call: &Call) -> FnResult<Response> {
    if !call.json::<DeleteDownload>()?.download_id.is_empty() {
        return Err(FnError::new(StatusCode::NOT_FOUND, "下载任务不存在"));
    }
    Ok(success(json!({"deleted":true})))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Payload {
    #[serde(default, rename = "trackGUID")]
    guid: String,
    session_key: Option<String>,
    duration_ms: Option<u64>,
    played_at: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Event {
    #[serde(alias = "event")]
    event_type: String,
    #[serde(default)]
    payload: Payload,
    session_key: Option<String>,
    duration_ms: Option<u64>,
    played_at: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Events {
    events: Vec<Event>,
    session_key: Option<String>,
    duration_ms: Option<u64>,
    played_at: Option<i64>,
}

pub async fn events(call: &Call) -> FnResult<Response> {
    let body: Events = call.json()?;
    if body.events.len() > 100 {
        return Err(FnError::bad_request("事件数量超限"));
    }
    for event in body.events {
        let (started, played) = match event.event_type.as_str() {
            "track_play" => (true, true),
            "started" | "track_start" => (true, false),
            "played" | "track_played" | "track_end" => (false, true),
            _ => continue,
        };
        let access = call.track_access(&event.payload.guid).await?;
        let session_key = event
            .payload
            .session_key
            .or(event.session_key)
            .or_else(|| body.session_key.clone())
            .unwrap_or_else(|| call.session().playback_id.clone());
        if session_key.is_empty() || session_key.len() > 128 {
            return Err(FnError::bad_request("播放会话标识无效"));
        }
        let duration_ms = event
            .payload
            .duration_ms
            .or(event.duration_ms)
            .or(body.duration_ms)
            .or_else(|| (access.track.duration_ms > 0).then_some(access.track.duration_ms));
        let played_at = event
            .payload
            .played_at
            .or(event.played_at)
            .or(body.played_at);
        call.recheck().await?;
        for kind in [PlaybackEvent::Started, PlaybackEvent::Played] {
            if kind == PlaybackEvent::Started && !started
                || kind == PlaybackEvent::Played && !played
            {
                continue;
            }
            call.host
                .playback_report(&PlaybackReportRequest {
                    user_id: call.user().id,
                    track_id: access.id.clone(),
                    event: kind,
                    client: "飞牛音乐".into(),
                    session_key: Some(session_key.clone()),
                    played_at: if kind == PlaybackEvent::Played {
                        played_at
                    } else {
                        None
                    },
                    duration_ms: if kind == PlaybackEvent::Played {
                        duration_ms
                    } else {
                        None
                    },
                })
                .await?;
        }
    }
    Ok(success(json!({})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lxsc_proto::Quality;

    fn media() -> PlaybackMedia {
        PlaybackMedia {
            delivery: MediaDelivery::Proxy,
            quality: Quality::K320,
            content_type: "audio/wav".into(),
            length: Some(1000),
            etag: Some("\"v1\"".into()),
            last_modified: None,
            digest: "资源一".into(),
        }
    }

    #[test]
    fn 续传同时校验资源指纹格式长度与实体校验值() {
        let first = media();
        let expected = Resume {
            validator: validator(&first),
            media: first.clone(),
            expires: Instant::now(),
            ambiguous: false,
        };
        let mut other = first.clone();
        other.last_modified = Some("Sun, 27 Oct 2024 03:33:20 GMT".into());
        assert!(same_representation(&expected, &other));
        other.digest = "资源二".into();
        assert!(!same_representation(&expected, &other));
        other = first.clone();
        other.length = Some(999);
        assert!(!same_representation(&expected, &other));
        other = first.clone();
        other.etag = Some("\"v2\"".into());
        assert!(!same_representation(&expected, &other));
        other = first;
        other.content_type = "audio/flac".into();
        assert!(!same_representation(&expected, &other));
    }

    #[test]
    fn 弱_etag_只能回落到有效最后修改时间() {
        let mut media = media();
        media.etag = Some("W/\"v1\"".into());
        assert_eq!(validator(&media), "");
        media.last_modified = Some("Sun, 27 Oct 2024 03:33:20 GMT".into());
        assert_eq!(validator(&media), media.last_modified.unwrap());
    }

    #[test]
    fn 下载只接受合法单范围并净化实际格式文件名() {
        for range in [
            "bytes=-10",
            "bytes=5-2",
            "bytes=0-1,4-5",
            "items=0-2",
            "bytes=a-",
            "bytes=18446744073709551616-",
        ] {
            let mut headers = HeaderMap::new();
            headers.insert("range", range.parse().unwrap());
            assert!(download_range(&headers).is_err(), "{range}");
        }
        let mut headers = HeaderMap::new();
        headers.insert("range", "bytes=0-".parse().unwrap());
        assert_eq!(download_range(&headers).unwrap().unwrap().start, 0);
        let name = disposition("中文/歌\\曲\n", "audio/flac");
        assert!(name.starts_with("attachment; filename*=UTF-8''"));
        assert!(name.ends_with("%2Eflac"));
        assert!(!name.contains('\n'));
    }
}
