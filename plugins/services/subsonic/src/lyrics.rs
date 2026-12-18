use lxsc_proto::{
    Lyrics, Track,
    host::{CatalogLyricFindRequest, CatalogLyricRequest},
};
use serde_json::{Value, json};

use crate::{
    RequestContext,
    objects::singer,
    response::{ApiError, ApiResult, Payload},
};

#[derive(Clone)]
struct Line {
    start: u64,
    value: String,
}

#[derive(Default)]
struct Parsed {
    lines: Vec<Line>,
    offset: i64,
    synced: bool,
}

pub(crate) async fn handle(ctx: &mut RequestContext, endpoint: &str) -> ApiResult<Payload> {
    if endpoint == "getLyricsBySongId" {
        let id = ctx.params.require("id")?;
        let track = ctx.track(&id, None).await?;
        let lyrics = match ctx
            .host
            .catalog_lyric(&CatalogLyricRequest {
                track_id: id,
                cached_only: None,
            })
            .await
        {
            Ok(lyrics) => lyrics,
            Err(error) => {
                let error = ApiError::from(error);
                if error.code == 70 {
                    return Ok(Payload::new("lyricsList", json!({"structuredLyrics": []})));
                }
                return Err(error);
            }
        };
        return Ok(Payload::new(
            "lyricsList",
            json!({"structuredLyrics": structured(&track, &lyrics)}),
        ));
    }
    let artist = ctx.params.get("artist").to_owned();
    let title = ctx.params.get("title").to_owned();
    let id = ctx.params.get("id").to_owned();
    let result = if !id.is_empty() {
        let track = ctx.track(&id, None).await?;
        let lyrics = ctx
            .host
            .catalog_lyric(&CatalogLyricRequest {
                track_id: id,
                cached_only: None,
            })
            .await
            .map_err(ApiError::from);
        lyrics.map(|lyrics| (track, lyrics))
    } else {
        if title.trim().is_empty() {
            return Ok(Payload::new(
                "lyrics",
                json!({"artist": artist, "title": title, "value": ""}),
            ));
        }
        ctx.host
            .catalog_lyric_find(&CatalogLyricFindRequest {
                artist: artist.clone(),
                title: title.clone(),
            })
            .await
            .map(|response| (response.track, response.lyrics))
            .map_err(ApiError::from)
    };
    match result {
        Ok((track, lyrics)) => Ok(Payload::new(
            "lyrics",
            json!({"artist": singer(&track), "title": track.name, "value": merged(&lyrics)}),
        )),
        Err(error) if error.code == 70 => Ok(Payload::new(
            "lyrics",
            json!({"artist": artist, "title": title, "value": ""}),
        )),
        Err(error) => Err(error),
    }
}

fn primary(lyrics: &Lyrics) -> Parsed {
    let standard = parse(&lyrics.lyric);
    let word = parse(lyrics.lxlyric.as_deref().unwrap_or_default());
    if standard.synced {
        standard
    } else if word.synced || standard.lines.is_empty() {
        word
    } else {
        standard
    }
}

fn structured(track: &Track, lyrics: &Lyrics) -> Vec<Value> {
    let primary = primary(lyrics);
    if primary.lines.is_empty() {
        return Vec::new();
    }
    let offset = primary.offset;
    let mut objects = vec![structured_object(track, "xxx", "", &primary, offset)];
    for (raw, lang, suffix) in [
        (lyrics.tlyric.as_deref(), "zho", " (翻译)"),
        (lyrics.rlyric.as_deref(), "rom", " (罗马音)"),
    ] {
        let parsed = parse(raw.unwrap_or_default());
        if !parsed.lines.is_empty() {
            objects.push(structured_object(
                track,
                lang,
                suffix,
                &parsed,
                if parsed.offset == 0 {
                    offset
                } else {
                    parsed.offset
                },
            ));
        }
    }
    objects
}

fn structured_object(
    track: &Track,
    lang: &str,
    suffix: &str,
    parsed: &Parsed,
    offset: i64,
) -> Value {
    let lines = parsed
        .lines
        .iter()
        .map(|line| {
            if parsed.synced {
                json!({"start": line.start, "value": line.value})
            } else {
                json!({"value": line.value})
            }
        })
        .collect::<Vec<_>>();
    json!({"lang": lang, "synced": parsed.synced, "displayArtist": singer(track), "displayTitle": format!("{}{suffix}", track.name), "offset": offset, "line": lines})
}

fn merged(lyrics: &Lyrics) -> String {
    let primary = primary(lyrics);
    if primary.lines.is_empty() {
        return String::new();
    }
    let mut lines = primary.lines;
    for raw in [lyrics.tlyric.as_deref(), lyrics.rlyric.as_deref()]
        .into_iter()
        .flatten()
    {
        let parsed = parse(raw);
        if parsed.synced == primary.synced {
            lines.extend(parsed.lines);
        }
    }
    if primary.synced {
        lines.sort_by_key(|line| line.start);
    }
    let mut output = Vec::new();
    if primary.offset != 0 {
        output.push(format!("[offset:{}]", primary.offset));
    }
    for line in lines {
        if primary.synced {
            let minutes = line.start / 60_000;
            let seconds = (line.start / 1_000) % 60;
            let ms = line.start % 1_000;
            let fraction = if ms % 10 == 0 {
                format!("{:02}", ms / 10)
            } else {
                format!("{ms:03}")
            };
            output.push(format!(
                "[{minutes:02}:{seconds:02}.{fraction}]{}",
                line.value
            ));
        } else {
            output.push(line.value);
        }
    }
    output.join("\n")
}

/// 有同步正文时优先同步行；只有说明标签或空时间行不算可用歌词。
fn parse(raw: &str) -> Parsed {
    let mut parsed = Parsed::default();
    let mut plain = Vec::new();
    for raw_line in raw.lines() {
        let mut text = raw_line.trim().trim_start_matches('\u{feff}');
        let mut starts = Vec::new();
        while let Some(suffix) = text.strip_prefix('[') {
            let Some((tag, rest)) = suffix.split_once(']') else {
                break;
            };
            if let Some(offset) = tag.strip_prefix("offset:") {
                if let Ok(offset) = offset.trim().parse::<i64>() {
                    parsed.offset = offset;
                }
            } else if let Some(start) = parse_time(tag) {
                starts.push(start);
            } else if !tag.contains(':') {
                break;
            }
            text = rest.trim_start();
        }
        let text = strip_word_times(text).trim().to_owned();
        if text.is_empty() {
            continue;
        }
        if starts.is_empty() {
            plain.push(Line {
                start: 0,
                value: text,
            });
        } else {
            parsed.lines.extend(starts.into_iter().map(|start| Line {
                start,
                value: text.clone(),
            }));
        }
    }
    parsed.synced = !parsed.lines.is_empty();
    if parsed.synced {
        parsed.lines.sort_by_key(|line| line.start);
    } else {
        parsed.lines = plain;
    }
    parsed
}

fn parse_time(tag: &str) -> Option<u64> {
    let (minutes, rest) = tag.split_once(':')?;
    let minutes = minutes.parse::<u64>().ok()?;
    let (seconds, fraction) = rest.split_once('.').unwrap_or((rest, ""));
    let seconds = seconds
        .parse::<u64>()
        .ok()
        .filter(|seconds| *seconds < 60)?;
    if !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let fraction = &fraction[..fraction.len().min(3)];
    let ms = if fraction.is_empty() {
        0
    } else {
        fraction.parse::<u64>().ok()? * 10u64.pow(3 - fraction.len() as u32)
    };
    minutes
        .checked_mul(60_000)?
        .checked_add(seconds * 1000)?
        .checked_add(ms)
        .filter(|value| *value <= i32::MAX as u64)
}

fn strip_word_times(text: &str) -> String {
    let mut output = String::new();
    let mut rest = text;
    while let Some(ch) = rest.chars().next() {
        if matches!(ch, '<' | '(') {
            let closing = if ch == '<' { '>' } else { ')' };
            if let Some(end) = rest.find(closing) {
                let tag = &rest[1..end];
                if tag.contains(',')
                    && tag
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || matches!(byte, b',' | b' ' | b'-'))
                {
                    rest = &rest[end + 1..];
                    continue;
                }
            }
        }
        output.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 多时间标签与偏移不会混入非同步说明() {
        let lyrics = parse(
            "[ti:歌曲]\n[offset:-500]\n说明\n[00:01.50][00:03.200]<0,100>第一行(1,20)\n[00:00.00]",
        );
        assert!(lyrics.synced);
        assert_eq!(lyrics.offset, -500);
        assert_eq!(
            lyrics
                .lines
                .iter()
                .map(|line| line.start)
                .collect::<Vec<_>>(),
            [1500, 3200]
        );
        assert_eq!(lyrics.lines[0].value, "第一行");
    }

    #[test]
    fn 无同步正文时回落普通行并忽略元信息() {
        let lyrics = parse("[ti:歌曲]\n[ar:歌手]\n第一行\n第二行\n[00:00.00]");
        assert!(!lyrics.synced);
        assert_eq!(lyrics.lines.len(), 2);
        assert!(parse("[ti:歌曲]\n[00:00.00]").lines.is_empty());
    }

    #[test]
    fn 毫秒精度与非法时间均有界() {
        assert_eq!(parse_time("01:02.3"), Some(62_300));
        assert_eq!(parse_time("00:01.003"), Some(1_003));
        assert_eq!(parse_time("00:60.1"), None);
        assert_eq!(parse_time("999999999999999999:00"), None);
    }
}
