use std::fmt;

/// 协议值的独立校验错误；不把凭据等输入原值放进错误消息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError {
    pub field: String,
    pub message: String,
}

impl ValidationError {
    pub fn new(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            message: message.into(),
        }
    }

    pub(crate) fn at(mut self, prefix: impl fmt::Display) -> Self {
        self.field = format!("{prefix}.{}", self.field);
        self
    }
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.field, self.message)
    }
}

impl std::error::Error for ValidationError {}

fn lower_id(value: &str, min: usize, max: usize, allow_hyphen: bool) -> bool {
    let bytes = value.as_bytes();
    (min..=max).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes[1..]
            .iter()
            .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || (allow_hyphen && b == b'-'))
}

pub const MAX_PLUGIN_ID_LEN: usize = 32;

pub fn validate_plugin_id(value: &str) -> bool {
    !matches!(value, "host" | "web") && lower_id(value, 2, MAX_PLUGIN_ID_LEN, true)
}

pub fn validate_segment(value: &str) -> bool {
    lower_id(value, 1, 32, true)
}

pub fn validate_platform_id(value: &str) -> bool {
    lower_id(value, 2, 8, false)
}

pub fn validate_field_key(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=64).contains(&bytes.len())
        && bytes[0].is_ascii_alphabetic()
        && bytes[1..]
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'_')
}

pub fn validate_handle(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

pub fn validate_track_key(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

pub fn validate_track_id(value: &str) -> bool {
    value
        .strip_prefix("tr-")
        .and_then(|rest| rest.split_once('-'))
        .is_some_and(|(platform, key)| validate_platform_id(platform) && validate_track_key(key))
}

pub(crate) fn is_hex(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 只校验清单中的包内相对文件路径。执行前仍须由宿主验证实际文件。
pub fn validate_entry_path(value: &str) -> bool {
    !value.starts_with('/')
        && !value.contains(['\\', '\0'])
        && !matches!(value.as_bytes(), [b'a'..=b'z' | b'A'..=b'Z', b':', ..])
        && value.split('/').all(|part| part != "..")
        && value
            .rsplit('/')
            .next()
            .is_some_and(|part| !part.is_empty() && part != ".")
}

/// 路由匹配原始 URI；仅接受 RFC 3986 可直接写入路径段的 ASCII 字符。
/// 不支持空段、点段、百分号转义、查询串或片段。
pub fn validate_root_path(value: &str) -> bool {
    let Some(rest) = value.strip_prefix('/') else {
        return false;
    };
    rest.split('/').all(|part| {
        !matches!(part, "" | "." | "..")
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@".contains(&b))
    })
}

/// 检查 SemVer 2.0.0 的文本语法；不把任意长度的版本分量转成整数。
pub fn validate_version(value: &str) -> bool {
    fn numeric(value: &str) -> bool {
        !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
    }

    fn canonical_numeric(value: &str) -> bool {
        numeric(value) && (value.len() == 1 || !value.starts_with('0'))
    }

    fn identifiers(value: &str, prerelease: bool) -> bool {
        value.split('.').all(|item| {
            !item.is_empty()
                && item.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && (!prerelease || !numeric(item) || canonical_numeric(item))
        })
    }

    let (release, build) = value
        .split_once('+')
        .map_or((value, None), |(release, build)| (release, Some(build)));
    let (core, prerelease) = release
        .split_once('-')
        .map_or((release, None), |(core, prerelease)| {
            (core, Some(prerelease))
        });
    let mut numbers = core.split('.');
    (0..3).all(|_| numbers.next().is_some_and(canonical_numeric))
        && numbers.next().is_none()
        && prerelease.is_none_or(|value| identifiers(value, true))
        && build.is_none_or(|value| identifiers(value, false))
}

/// 返回标准带填充 Base64 解码后的长度，不分配解码缓冲区。
pub fn base64_decoded_len(value: &str) -> Option<usize> {
    fn sextet(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }

    let bytes = value.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let padding = if bytes.ends_with(b"==") {
        2
    } else {
        usize::from(bytes.ends_with(b"="))
    };
    let data = &bytes[..bytes.len() - padding];
    if data.iter().any(|&b| sextet(b).is_none()) {
        return None;
    }
    if padding != 0 {
        let mask = if padding == 2 { 0b1111 } else { 0b11 };
        if sextet(*data.last()?)? & mask != 0 {
            return None;
        }
    }
    Some(bytes.len() / 4 * 3 - padding)
}

pub(crate) fn require_page(page: u32) -> Result<(), ValidationError> {
    if page == 0 {
        return Err(ValidationError::new("page", "页码从 1 开始"));
    }
    Ok(())
}

/// 可区分缺失字段与显式 null；由外层 serde `default` 处理缺失。
pub(crate) fn deserialize_present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}
