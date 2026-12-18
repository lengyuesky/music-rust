use axum::response::Response;
use lxsc_proto::{Lyrics, host::CatalogLyricRequest};
use serde_json::json;

use crate::{
    common::{Call, FnError, FnResult, success},
    ids::identifier,
};

#[derive(Clone)]
struct Line {
    start: u64,
    text: String,
}

struct Parsed {
    lines: Vec<Line>,
    plain: Vec<String>,
    offset: i64,
}

fn timestamp(value: &str) -> Option<u64> {
    let (minutes, seconds) = value.split_once(':')?;
    if !minutes.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let (seconds, fraction) = seconds.split_once('.').unwrap_or((seconds, ""));
    if seconds.is_empty()
        || !seconds.bytes().all(|byte| byte.is_ascii_digit())
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let minutes = minutes.parse::<u64>().ok()?;
    let seconds = seconds.parse::<u64>().ok()?;
    let mut ms = 0;
    for (index, byte) in fraction.bytes().take(3).enumerate() {
        ms += u64::from(byte - b'0') * [100, 10, 1][index];
    }
    minutes
        .checked_mul(60_000)?
        .checked_add(seconds.checked_mul(1000)?)?
        .checked_add(ms)
}

fn clean_text(value: &str) -> String {
    let mut result = String::new();
    let mut rest = value;
    while let Some((index, opener)) = rest.char_indices().find(|(_, ch)| matches!(ch, '<' | '(')) {
        result.push_str(&rest[..index]);
        rest = &rest[index..];
        let closer = if opener == '<' { '>' } else { ')' };
        if let Some(end) = rest.find(closer) {
            let body = &rest[1..end];
            if body.contains(',')
                && body
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || byte == b',' || byte == b'-')
            {
                rest = &rest[end + 1..];
                continue;
            }
        }
        result.push(opener);
        rest = &rest[opener.len_utf8()..];
    }
    result.push_str(rest);
    result.trim().to_owned()
}

fn parse(raw: &str) -> Parsed {
    let mut parsed = Parsed {
        lines: vec![],
        plain: vec![],
        offset: 0,
    };
    for value in raw.lines() {
        let mut rest = value.trim();
        let mut times = Vec::new();
        while let Some(tail) = rest.strip_prefix('[') {
            let Some((tag, next)) = tail.split_once(']') else {
                break;
            };
            if let Some(offset) = tag.strip_prefix("offset:") {
                if let Ok(value) = offset.trim().parse() {
                    parsed.offset = value;
                }
            } else if let Some(time) = timestamp(tag) {
                times.push(time);
            } else if !tag.contains(':') {
                break;
            }
            rest = next;
        }
        let text = clean_text(rest);
        if text.is_empty() {
            continue;
        }
        parsed.plain.push(text.clone());
        for start in times {
            parsed.lines.push(Line {
                start,
                text: text.clone(),
            });
        }
    }
    parsed
}

fn primary(lyrics: &Lyrics) -> Parsed {
    let parsed = parse(&lyrics.lyric);
    if !parsed.plain.is_empty() {
        parsed
    } else {
        parse(lyrics.lxlyric.as_deref().unwrap_or_default())
    }
}

pub fn usable(lyrics: &Lyrics) -> bool {
    !primary(lyrics).plain.is_empty()
}

fn content(lyrics: &Lyrics) -> Option<(String, bool, i64)> {
    let mut primary = primary(lyrics);
    if primary.plain.is_empty() {
        return None;
    }
    if primary.lines.is_empty() {
        return Some((primary.plain.join("\n"), false, primary.offset));
    }
    for raw in [&lyrics.tlyric, &lyrics.rlyric].into_iter().flatten() {
        primary.lines.extend(parse(raw).lines);
    }
    // 不修改宿主缓存，不把 offset 再次应用到时间标签；同一时间保持原文、译文、罗马音的顺序。
    primary.lines.sort_by_key(|line| line.start);
    let content = primary
        .lines
        .into_iter()
        .map(|line| {
            format!(
                "[{:02}:{:02}.{:03}]{}",
                line.start / 60_000,
                line.start % 60_000 / 1000,
                line.start % 1000,
                line.text
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    Some((content, true, primary.offset))
}

pub async fn list(call: &Call) -> FnResult<Response> {
    let access = call.track_access(call.query("trackGUID")).await?;
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(12),
        call.host.catalog_lyric(&CatalogLyricRequest {
            track_id: access.id.clone(),
            cached_only: None,
        }),
    )
    .await;
    let mut items = Vec::new();
    let mut preferred = String::new();
    match result {
        Ok(Ok(lyrics)) => {
            if let Some((content, is_lrc, offset)) = content(&lyrics) {
                preferred = identifier("lyric", &access.id);
                items.push(
                    json!({"guid":preferred,"content":content,"isLRC":is_lrc,"offset":offset}),
                );
            }
        }
        Ok(Err(error)) => {
            let error = FnError::from(error);
            if matches!(
                error.status,
                axum::http::StatusCode::SERVICE_UNAVAILABLE
                    | axum::http::StatusCode::TOO_MANY_REQUESTS
            ) {
                return Err(error);
            }
        }
        Err(_) => {}
    }
    Ok(success(json!({"list":items,"preferred":preferred})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 歌词合并保留毫秒与独立偏移() {
        let lyrics = Lyrics {
            lyric: "[offset:-250]\n[00:01.234]原文\n[00:02.345]第二行".into(),
            tlyric: Some("[00:01.234]译文".into()),
            rlyric: Some("[00:01.234]roma".into()),
            lxlyric: None,
        };
        let (text, lrc, offset) = content(&lyrics).unwrap();
        assert!(lrc);
        assert_eq!(offset, -250);
        assert_eq!(
            text,
            "[00:01.234]原文\n[00:01.234]译文\n[00:01.234]roma\n[00:02.345]第二行"
        );
        assert!(lyrics.lyric.contains("[offset:-250]"));
    }

    #[test]
    fn 空行元信息与纯文本不伪造时间轴() {
        let lyrics = Lyrics {
            lyric: "[ti:名称]\n[00:01.00]".into(),
            tlyric: None,
            rlyric: None,
            lxlyric: None,
        };
        assert!(!usable(&lyrics));
        let lyrics = Lyrics {
            lyric: "无时间的歌词\n第二行".into(),
            ..lyrics
        };
        assert_eq!(
            content(&lyrics).unwrap(),
            ("无时间的歌词\n第二行".into(), false, 0)
        );
    }

    #[test]
    fn 多标签和逐字标签都能转成普通_lrc() {
        let parsed = parse("[00:01.2][00:02.03]<1,2>歌词(3,4)");
        assert_eq!(parsed.lines.len(), 2);
        assert_eq!(parsed.lines[0].start, 1200);
        assert_eq!(parsed.lines[1].start, 2030);
        assert_eq!(parsed.lines[0].text, "歌词");
    }
}
