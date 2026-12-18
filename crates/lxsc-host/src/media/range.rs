//! 单一字节范围与严格下载匹配；不根据文件名或自由错误字符串猜测续传安全性。

use http::{HeaderMap, StatusCode, header};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ByteRange {
    From { start: u64, end: Option<u64> },
    Suffix(u64),
}
impl ByteRange {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        let value = value.strip_prefix("bytes=")?;
        let (first, last) = value.split_once('-')?;
        if value.contains(',')
            || first.bytes().any(|b| !b.is_ascii_digit())
            || last.bytes().any(|b| !b.is_ascii_digit())
        {
            return None;
        }
        if first.is_empty() {
            let count = last.parse().ok()?;
            return (count > 0).then_some(Self::Suffix(count));
        }
        let start = first.parse().ok()?;
        let end = if last.is_empty() {
            None
        } else {
            Some(last.parse().ok()?)
        };
        if end.is_some_and(|end| end < start) {
            return None;
        }
        Some(Self::From { start, end })
    }
    pub(crate) fn span(self, total: u64) -> Option<(u64, u64)> {
        if total == 0 {
            return None;
        }
        match self {
            Self::From { start, end } if start < total => {
                Some((start, end.unwrap_or(total - 1).min(total - 1)))
            }
            Self::Suffix(count) => Some((total.saturating_sub(count), total - 1)),
            _ => None,
        }
    }
    pub(crate) fn redirect_safe(self, length: Option<u64>) -> bool {
        match self {
            Self::From { start: 0, .. } => true,
            Self::Suffix(count) => length.is_some_and(|total| count >= total),
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ContentRange {
    pub start: u64,
    pub end: u64,
    pub total: u64,
}
impl ContentRange {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        let (span, total) = value.strip_prefix("bytes ")?.split_once('/')?;
        let (start, end) = span.split_once('-')?;
        let value = Self {
            start: start.parse().ok()?,
            end: end.parse().ok()?,
            total: total.parse().ok()?,
        };
        (value.end >= value.start && value.total > value.end).then_some(value)
    }
}

pub(crate) fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}
pub(crate) fn media_length(status: StatusCode, headers: &HeaderMap) -> Option<u64> {
    if status == StatusCode::PARTIAL_CONTENT {
        Some(ContentRange::parse(header_text(headers, header::CONTENT_RANGE.as_str())?)?.total)
    } else if status == StatusCode::OK {
        header_text(headers, header::CONTENT_LENGTH.as_str())?
            .parse()
            .ok()
    } else {
        None
    }
}

pub(crate) fn validator_matches(value: &str, headers: &HeaderMap) -> bool {
    if value.starts_with('"') {
        return !value.starts_with("W/")
            && header_text(headers, header::ETAG.as_str()) == Some(value);
    }
    httpdate::parse_http_date(value)
        .ok()
        .zip(
            header_text(headers, header::LAST_MODIFIED.as_str())
                .and_then(|v| httpdate::parse_http_date(v).ok()),
        )
        .is_some_and(|(expected, actual)| expected == actual)
}

pub(crate) fn strict_match(
    range: Option<ByteRange>,
    if_range: Option<&str>,
    status: StatusCode,
    headers: &HeaderMap,
) -> bool {
    let Some(range) = range else {
        return status == StatusCode::OK;
    };
    if status == StatusCode::OK {
        return matches!(
            range,
            ByteRange::From {
                start: 0,
                end: None
            }
        );
    }
    if status != StatusCode::PARTIAL_CONTENT {
        return false;
    }
    let Some(actual) =
        header_text(headers, header::CONTENT_RANGE.as_str()).and_then(ContentRange::parse)
    else {
        return false;
    };
    if range.span(actual.total) != Some((actual.start, actual.end)) {
        return false;
    }
    if let Some(raw) = header_text(headers, header::CONTENT_LENGTH.as_str())
        && raw.parse::<u64>().ok() != Some(actual.end - actual.start + 1)
    {
        return false;
    }
    if actual.start > 0 {
        return if_range.is_some_and(|value| validator_matches(value, headers));
    }
    // 起点为零可重新拿整份文件；一旦指定 If-Range，206 仍须匹配该资源。
    if_range.is_none_or(|value| validator_matches(value, headers))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn 续传支持日期校验器且拒绝弱标签错误偏移与后缀误合并() {
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_RANGE, "bytes 90-99/100".parse().unwrap());
        headers.insert(header::CONTENT_LENGTH, "10".parse().unwrap());
        headers.insert(header::ETAG, "\"v1\"".parse().unwrap());
        headers.insert(
            header::LAST_MODIFIED,
            "Wed, 02 Dec 2026 00:00:00 GMT".parse().unwrap(),
        );
        let suffix = ByteRange::parse("bytes=-10");
        assert!(strict_match(
            suffix,
            Some("Wed, 02 Dec 2026 00:00:00 GMT"),
            StatusCode::PARTIAL_CONTENT,
            &headers
        ));
        assert!(!strict_match(
            suffix,
            Some("Tue, 01 Dec 2026 00:00:00 GMT"),
            StatusCode::PARTIAL_CONTENT,
            &headers
        ));
        assert!(!strict_match(
            suffix,
            Some("W/\"v1\""),
            StatusCode::PARTIAL_CONTENT,
            &headers
        ));
        headers.insert(header::CONTENT_RANGE, "bytes 89-98/100".parse().unwrap());
        assert!(!strict_match(
            suffix,
            Some("\"v1\""),
            StatusCode::PARTIAL_CONTENT,
            &headers
        ));
        assert!(!strict_match(
            ByteRange::parse("bytes=0-9"),
            None,
            StatusCode::OK,
            &headers
        ));
        assert!(!suffix.unwrap().redirect_safe(Some(100)));
    }

    #[test]
    fn 严格续传要求范围长度与强校验器都匹配() {
        let mut h = HeaderMap::new();
        h.insert(header::CONTENT_RANGE, "bytes 10-99/100".parse().unwrap());
        h.insert(header::CONTENT_LENGTH, "90".parse().unwrap());
        h.insert(header::ETAG, "\"a\"".parse().unwrap());
        let r = ByteRange::parse("bytes=10-");
        assert!(strict_match(
            r,
            Some("\"a\""),
            StatusCode::PARTIAL_CONTENT,
            &h
        ));
        assert!(!strict_match(r, None, StatusCode::PARTIAL_CONTENT, &h));
        assert!(!strict_match(
            r,
            Some("\"b\""),
            StatusCode::PARTIAL_CONTENT,
            &h
        ));
        assert!(!strict_match(r, Some("\"a\""), StatusCode::OK, &h));
        assert!(ByteRange::parse("bytes=1-0").is_none());
        assert!(ByteRange::parse("bytes=0-1,2-3").is_none());
        assert!(!r.unwrap().redirect_safe(Some(100)));
        assert!(ByteRange::parse("bytes=0-").unwrap().redirect_safe(None));
        h.insert(header::CONTENT_LENGTH, "89".parse().unwrap());
        assert!(!strict_match(
            r,
            Some("\"a\""),
            StatusCode::PARTIAL_CONTENT,
            &h
        ));
    }
}
