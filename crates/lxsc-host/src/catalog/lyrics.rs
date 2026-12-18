//! 歌词：平台 → 音源实例 → 安全自定义接口，只缓存有正文的成功结果；传统查找优先已见曲目。

use std::{sync::atomic::Ordering, time::Duration};

use http::{HeaderMap, HeaderValue, header};
use lxsc_proto::{
    Lyrics, Track, TrackMediaRequest,
    host::{CatalogLyricFindResponse, CatalogSearchRequest},
};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::template::{TemplateValues, expand_template};

use super::{
    Catalog, CatalogError, CatalogResult, MetadataHttpResponse,
    backend::Operation,
    cache::{Fetched, Policy},
    ids::parse_track_id,
};

pub(crate) const MAX_LYRICS_BYTES: usize = 256 * 1024;
const LYRIC_TTL: Duration = Duration::from_secs(6 * 60 * 60);

pub(super) fn track_fields(track: &Track) -> TemplateValues {
    [
        ("title", track.name.clone()),
        (
            "artist",
            track
                .artists
                .iter()
                .map(|artist| artist.name.as_str())
                .collect::<Vec<_>>()
                .join("、"),
        ),
        (
            "album",
            track
                .album
                .as_ref()
                .map_or_else(String::new, |album| album.name.clone()),
        ),
        ("id", track.key.clone()),
        ("source", track.platform.clone()),
        ("trackId", track.host_id()),
        // Go 模板 duration 使用秒；协议 Track 本身仍使用毫秒。
        ("duration", (track.duration_ms / 1000).to_string()),
    ]
    .into_iter()
    .map(|(key, value)| (key.into(), value))
    .collect()
}

fn numeric_pair(text: &str) -> bool {
    text.split_once(',').is_some_and(|(a, b)| {
        !a.is_empty()
            && !b.is_empty()
            && a.bytes().all(|byte| byte.is_ascii_digit())
            && b.bytes().all(|byte| byte.is_ascii_digit())
    })
}

fn wordless(text: &str) -> String {
    let mut out = String::new();
    let mut tail = text;
    while let Some(index) = tail.find(['<', '(']) {
        out.push_str(&tail[..index]);
        tail = &tail[index..];
        let close = if tail.starts_with('<') { '>' } else { ')' };
        if let Some(end) = tail.find(close)
            && numeric_pair(&tail[1..end])
        {
            tail = &tail[end + 1..];
        } else {
            out.push_str(&tail[..1]);
            tail = &tail[1..];
        }
    }
    out.push_str(tail);
    out
}

fn time_tag(text: &str) -> bool {
    let Some((minutes, seconds)) = text.split_once(':') else {
        return false;
    };
    if minutes.is_empty() || minutes.len() > 3 || !minutes.bytes().all(|byte| byte.is_ascii_digit())
    {
        return false;
    }
    let (seconds, fraction) = seconds
        .split_once(['.', ':'])
        .map_or((seconds, None), |(seconds, fraction)| {
            (seconds, Some(fraction))
        });
    !seconds.is_empty()
        && seconds.len() <= 2
        && seconds.bytes().all(|byte| byte.is_ascii_digit())
        && fraction.is_none_or(|fraction| {
            !fraction.is_empty()
                && fraction.len() <= 3
                && fraction.bytes().all(|byte| byte.is_ascii_digit())
        })
}

fn lyric_body(raw: &str) -> bool {
    for line in raw
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        if let Some(inner) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
            && inner.split_once(':').is_some_and(|(name, _)| {
                !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_alphabetic())
            })
        {
            continue;
        }
        let mut after_last_tag = line;
        let mut tail = line;
        while let Some(index) = tail.find('[') {
            tail = &tail[index + 1..];
            let Some(end) = tail.find(']') else {
                break;
            };
            if time_tag(&tail[..end]) {
                after_last_tag = &tail[end + 1..];
            }
            tail = &tail[end + 1..];
        }
        if !wordless(after_last_tag).trim().is_empty() {
            return true;
        }
    }
    false
}

pub(super) fn usable_lyrics(lyrics: &Lyrics) -> bool {
    lyrics
        .lyric
        .len()
        .saturating_add(lyrics.tlyric.as_ref().map_or(0, String::len))
        .saturating_add(lyrics.rlyric.as_ref().map_or(0, String::len))
        .saturating_add(lyrics.lxlyric.as_ref().map_or(0, String::len))
        <= MAX_LYRICS_BYTES
        && !lyrics.lyric.contains('\0')
        && (lyric_body(&lyrics.lyric) || lyrics.lxlyric.as_deref().is_some_and(lyric_body))
}

pub(super) fn matches_lyric_track(track: &Track, artist: &str, title: &str) -> bool {
    let title = title.trim().to_lowercase();
    if title.is_empty() || track.name.trim().to_lowercase() != title {
        return false;
    }
    let artist = artist.trim().to_lowercase();
    artist.is_empty()
        || track
            .artists
            .first()
            .is_some_and(|candidate| candidate.name.trim().to_lowercase() == artist)
        || track
            .artists
            .iter()
            .map(|artist| artist.name.trim())
            .collect::<Vec<_>>()
            .join("、")
            .to_lowercase()
            == artist
}

fn empty_lyrics(lyric: String) -> Lyrics {
    Lyrics {
        lyric,
        tlyric: None,
        rlyric: None,
        lxlyric: None,
    }
}

fn json_lyrics(value: Value, depth: usize) -> Lyrics {
    if depth > 3 {
        return empty_lyrics(String::new());
    }
    if let Some(text) = value.as_str() {
        return empty_lyrics(text.into());
    }
    let field = |names: &[&str]| {
        names.iter().find_map(|name| {
            value
                .get(name)
                .and_then(|field| {
                    field
                        .as_str()
                        .or_else(|| field.get("lyric").and_then(Value::as_str))
                })
                .filter(|text| !text.trim().is_empty())
                .map(str::to_owned)
        })
    };
    let result = Lyrics {
        lyric: field(&["lyric", "lrc", "syncedLyrics", "lyrics", "plainLyrics"])
            .unwrap_or_default(),
        tlyric: field(&["tlyric", "tLyric", "translatedLyrics"]),
        rlyric: field(&["rlyric", "rLyric", "romanizedLyrics"]),
        lxlyric: field(&["lxlyric", "lxLyric"]),
    };
    if !usable_lyrics(&result)
        && let Some(data) = value.get("data")
    {
        return json_lyrics(data.clone(), depth + 1);
    }
    result
}

pub(super) fn parse_custom_lyrics(response: MetadataHttpResponse) -> CatalogResult<Lyrics> {
    if response.status != 200 || response.body.len() > MAX_LYRICS_BYTES {
        return Err(CatalogError::upstream("自定义歌词接口状态或正文长度无效"));
    }
    let body = std::str::from_utf8(&response.body)
        .map_err(|_| CatalogError::upstream("自定义歌词不是 UTF-8"))?
        .trim_start_matches('\u{feff}')
        .trim();
    let content_type = response.content_type.unwrap_or_default().to_lowercase();
    let lower = body.to_lowercase();
    if body.is_empty()
        || body.contains('\0')
        || body.starts_with('<')
        || content_type.contains("xml")
        || content_type.contains("javascript")
        || ["<html", "<!doctype", "<body", "<script"]
            .iter()
            .any(|tag| lower.contains(tag))
    {
        return Err(CatalogError::upstream("自定义歌词接口没有返回歌词正文"));
    }
    let json = serde_json::from_str::<Value>(body);
    let lyrics = if content_type.contains("json")
        || body.starts_with(['{', '"'])
        || (body.starts_with('[') && json.is_ok())
    {
        json_lyrics(
            json.map_err(|_| CatalogError::upstream("自定义歌词 JSON 无效"))?,
            0,
        )
    } else {
        empty_lyrics(body.into())
    };
    if !usable_lyrics(&lyrics) {
        return Err(CatalogError::upstream("自定义歌词接口没有返回歌词正文"));
    }
    Ok(lyrics)
}

impl Catalog {
    fn lyric_key(&self, id: &str, url: &str, allow_private: bool) -> String {
        let scope = if allow_private { "private" } else { "public" };
        // 与注入时的代次更新共用读写锁，不能把旧提供者误配到新代次。
        let source = self.0.source.read().unwrap();
        let key = format!(
            "{scope}\0{url}\0{}\0{}\0{}",
            self.0.source_generation.load(Ordering::Acquire),
            source.cache_key(),
            self.0.http_generation.load(Ordering::Acquire)
        );
        format!("lyric/{id}/{}", hex::encode(Sha256::digest(key.as_bytes())))
    }

    pub(crate) async fn lyric(&self, track_id: &str, cached_only: bool) -> CatalogResult<Lyrics> {
        parse_track_id(track_id)?;
        let settings = self.settings().await?;
        let key = self.lyric_key(
            track_id,
            &settings.custom_lyrics_url,
            settings.network_allow_private,
        );
        if let Some(Ok(value)) = self.0.cache.peek(&key) {
            let lyrics = serde_json::from_value::<Lyrics>(value)
                .map_err(|_| CatalogError::internal("歌词缓存无效"))?;
            if usable_lyrics(&lyrics) {
                return Ok(lyrics);
            }
        }
        if let Some(lyrics) = self
            .0
            .db
            .catalog_lyric_at(track_id, &key, self.0.clock.now_ms())
            .await
            .map_err(CatalogError::database)?
            && usable_lyrics(&lyrics)
        {
            return Ok(lyrics);
        }
        if cached_only {
            return Err(CatalogError::not_found("本地没有可用歌词缓存"));
        }
        let _permit = self.0.foreground.acquire().await?;
        let track = self.track(track_id, false).await?;
        let catalog = self.clone();
        let cache_key = key.clone();
        let value = self
            .0
            .cache
            .load(
                key,
                Policy {
                    ttl: LYRIC_TTL,
                    failures: false,
                    keep_alive: false,
                    deadline: Duration::from_secs(12),
                },
                move || async move {
                    let lyrics = catalog
                        .load_lyric(
                            &track,
                            &settings.custom_lyrics_url,
                            settings.network_allow_private,
                        )
                        .await?;
                    // 持久化只是成功歌词缓存，失败不妨碍当次交付；配置指纹阻止旧接口污染新缓存。
                    if let Err(error) = catalog
                        .0
                        .db
                        .cache_catalog_lyric(
                            track.host_id(),
                            cache_key,
                            lyrics.clone(),
                            catalog.0.clock.now_ms(),
                        )
                        .await
                    {
                        tracing::warn!(%error, "成功歌词暂未写入缓存库");
                    }
                    Ok(Fetched::cached(
                        serde_json::to_value(lyrics)
                            .map_err(|_| CatalogError::internal("歌词序列化失败"))?,
                    ))
                },
            )
            .await?;
        serde_json::from_value(value).map_err(|_| CatalogError::internal("歌词缓存无效"))
    }

    async fn load_lyric(
        &self,
        track: &Track,
        custom_url: &str,
        allow_private: bool,
    ) -> CatalogResult<Lyrics> {
        let custom = !custom_url.is_empty();
        let mut last = CatalogError::not_found("没有找到可用歌词");
        if self.supports(&track.platform, lxsc_proto::PlatformCapability::Lyric) {
            let budget = Duration::from_secs(if custom { 4 } else { 8 });
            match tokio::time::timeout(
                budget,
                self.call(
                    &track.platform,
                    Operation::Lyric,
                    &TrackMediaRequest {
                        track: track.clone(),
                    },
                    Duration::ZERO,
                ),
            )
            .await
            {
                Ok(Ok(lyrics)) => return Ok(lyrics),
                Ok(Err(error)) => last = error,
                Err(_) => last = CatalogError::timeout(),
            }
        }
        let source = self.0.source.read().unwrap().clone();
        match tokio::time::timeout(
            Duration::from_secs(if custom { 3 } else { 8 }),
            source.lyric(track),
        )
        .await
        {
            Ok(Ok(Some(lyrics))) if usable_lyrics(&lyrics) => return Ok(lyrics),
            Ok(Err(error)) => {
                tracing::debug!(%error, "音源歌词回落失败");
            }
            _ => {}
        }
        if custom {
            let url = expand_template(custom_url, &track_fields(track))
                .map_err(|_| CatalogError::bad_request("自定义歌词模板无效"))?;
            let http = self.0.metadata_http.read().unwrap().clone();
            let result = tokio::time::timeout(Duration::from_secs(5), async {
                let _permit = self.0.custom.acquire().await?;
                let mut headers = HeaderMap::new();
                headers.insert(
                    header::ACCEPT,
                    HeaderValue::from_static("application/json, text/plain, application/x-lrc"),
                );
                headers.insert(
                    header::ACCEPT_ENCODING,
                    HeaderValue::from_static("identity"),
                );
                // 请求约束与缓存指纹使用同一策略快照，公网任务不能被并发设置更新放宽。
                http.get_scoped(&url, headers, allow_private)
                    .await
                    .map_err(|error| {
                        tracing::debug!(%error, "自定义歌词安全 GET 失败");
                        CatalogError::upstream("自定义歌词接口请求失败")
                    })
            })
            .await;
            match result {
                Ok(Ok(Some(response))) => return parse_custom_lyrics(response),
                Ok(Ok(None)) => {} // 可控测试出口可省略此层，不能覆盖此前更准确的平台错误。
                Ok(Err(error)) => last = error,
                Err(_) => last = CatalogError::timeout(),
            }
        }
        Err(last)
    }

    pub(crate) async fn lyric_find(
        &self,
        artist: &str,
        title: &str,
    ) -> CatalogResult<CatalogLyricFindResponse> {
        if title.trim().is_empty()
            || title.len() > 1024
            || artist.len() > 1024
            || title.contains('\0')
            || artist.contains('\0')
        {
            return Err(CatalogError::bad_request("歌词查找的歌手或歌名无效"));
        }
        let local = self
            .0
            .db
            .lyric_track_candidates(title, self.0.clock.now_ms())
            .await
            .map_err(CatalogError::database)?;
        let mut track = local
            .into_iter()
            .find(|track| matches_lyric_track(track, artist, title));
        if track.is_none() {
            track = self
                .0
                .db
                .search_tracks(title.trim(), 100, 0)
                .await
                .map_err(CatalogError::database)?
                .items
                .into_iter()
                .find(|track| matches_lyric_track(track, artist, title));
        }
        let track = if let Some(track) = track {
            track
        } else {
            self.search_tracks(CatalogSearchRequest {
                query: format!("{} {}", title.trim(), artist.trim()).trim().into(),
                platforms: None,
                page: 1,
                limit: 20,
            })
            .await?
            .items
            .into_iter()
            .find(|track| matches_lyric_track(track, artist, title))
            .ok_or_else(|| CatalogError::not_found("没有找到歌手与歌名匹配的曲目"))?
        };
        self.remember(std::slice::from_ref(&track)).await?;
        let lyrics = self.lyric(&track.host_id(), false).await?;
        Ok(CatalogLyricFindResponse { track, lyrics })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 搬运旧版空歌词与逐字歌词用例() {
        for raw in [
            "",
            " \r\n\t",
            "[ti:歌名]\n[offset:100]",
            "[00:00.00]\n[00:01.00]",
            "[00:01.00]<0,100>",
        ] {
            assert!(!usable_lyrics(&empty_lyrics(raw.into())), "{raw}");
        }
        assert!(usable_lyrics(&Lyrics {
            lxlyric: Some("[00:01.00]<0,100>歌词".into()),
            ..empty_lyrics(String::new())
        }));
        assert!(usable_lyrics(&empty_lyrics(
            "\u{feff}[ti:歌曲]\n第一行\n第二行".into()
        )));
        assert!(usable_lyrics(&empty_lyrics(
            "[offset:-250]\n[00:01.50]歌词".into()
        )));
    }

    #[test]
    fn 自定义接口兼容嵌套数据与原文并拒绝网页错误页() {
        for (body, content_type, expected) in [
            ("[00:01.00]原文", "text/html", "[00:01.00]原文"),
            (
                "{\"data\":{\"lrc\":{\"lyric\":\"[00:01.00]原文\"},\"tlyric\":\"翻译\"}}",
                "application/json",
                "[00:01.00]原文",
            ),
            ("\"纯文本\"", "application/json", "纯文本"),
        ] {
            let result = parse_custom_lyrics(MetadataHttpResponse {
                status: 200,
                content_type: Some(content_type.into()),
                body: body.as_bytes().to_vec(),
            })
            .unwrap();
            assert_eq!(result.lyric, expected);
        }
        for body in ["<html>错误</html>", "[00:01.00]", "[ti:歌曲]", "\0", "[]"] {
            assert!(
                parse_custom_lyrics(MetadataHttpResponse {
                    status: 200,
                    content_type: None,
                    body: body.as_bytes().to_vec()
                })
                .is_err(),
                "{body}"
            );
        }
    }
}
