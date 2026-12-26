//! 自定义歌词/封面接口共用的模板边界：元数据只能进入路径或查询值，不能改变主机。
//! 这里只做静态公网目标校验，不解析 DNS；真正连接与重定向必须经宿主的安全出站客户端。

use std::{collections::BTreeMap, net::IpAddr, sync::LazyLock};

use ipnet::IpNet;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use url::Url;

pub(crate) type TemplateValues = BTreeMap<String, String>;
const FIELDS: [&str; 7] = [
    "title", "artist", "album", "id", "source", "trackId", "duration",
];
const PATH_VALUE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

#[derive(Debug, Clone, thiserror::Error)]
#[error(
    "接口地址必须是公网 HTTP(S) 标准端口地址，占位符仅支持 title、artist、album、id、source、trackId、duration"
)]
pub(crate) struct TemplateError;

static DENIED: LazyLock<Vec<IpNet>> = LazyLock::new(|| {
    [
        "0.0.0.0/8",
        "10.0.0.0/8",
        "100.64.0.0/10",
        "127.0.0.0/8",
        "169.254.0.0/16",
        "172.16.0.0/12",
        "192.0.0.0/24",
        "192.0.2.0/24",
        "192.31.196.0/24",
        "192.52.193.0/24",
        "192.175.48.0/24",
        "192.88.99.0/24",
        "192.168.0.0/16",
        "198.18.0.0/15",
        "198.51.100.0/24",
        "203.0.113.0/24",
        "224.0.0.0/3",
        "2001::/23",
        "2001:db8::/32",
        "2002::/16",
        "2620:4f:8000::/48",
        "3fff::/20",
    ]
    .iter()
    .map(|prefix| prefix.parse().expect("内置地址段有效"))
    .collect()
});

fn public_ip(ip: IpAddr) -> bool {
    if ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_multicast()
        || DENIED.iter().any(|prefix| prefix.contains(&ip))
    {
        return false;
    }
    match ip {
        IpAddr::V4(ip) => !ip.is_private() && !ip.is_link_local() && !ip.is_broadcast(),
        IpAddr::V6(ip) => "2000::/3"
            .parse::<IpNet>()
            .expect("内置 IPv6 地址段有效")
            .contains(&IpAddr::V6(ip)),
    }
}

fn valid_target(url: &Url) -> bool {
    if !matches!(url.scheme(), "http" | "https")
        || url.cannot_be_a_base()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.as_str().len() > 4096
        || url.port().is_some_and(|port| port != 80 && port != 443)
    {
        return false;
    }
    match url.host() {
        Some(url::Host::Ipv4(ip)) => public_ip(ip.into()),
        Some(url::Host::Ipv6(ip)) => public_ip(ip.into()),
        Some(url::Host::Domain(host)) => {
            !host.is_empty()
                && host.len() <= 253
                && !host.starts_with('.')
                && !host.contains("..")
                && host
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
        }
        None => false,
    }
}

pub(crate) fn valid_percent_encoding(text: &str) -> bool {
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%'
            && !(bytes.next().is_some_and(|byte| byte.is_ascii_hexdigit())
                && bytes.next().is_some_and(|byte| byte.is_ascii_hexdigit()))
        {
            return false;
        }
    }
    true
}

fn valid_slots(text: &str) -> bool {
    replace_slots(text, |_| "value".to_owned()).is_ok()
}

/// 单次替换：曲名里包含 {artist} 等字面文本时，绝不二次展开。
fn replace_slots(
    text: &str,
    mut value: impl FnMut(&str) -> String,
) -> Result<(String, bool), TemplateError> {
    let mut out = String::with_capacity(text.len());
    let mut tail = text;
    let mut used = false;
    while let Some(index) = tail.find(['{', '}']) {
        out.push_str(&tail[..index]);
        tail = &tail[index..];
        if !tail.starts_with('{') {
            return Err(TemplateError);
        }
        let end = tail.find('}').ok_or(TemplateError)?;
        let field = &tail[1..end];
        if !FIELDS.contains(&field) {
            return Err(TemplateError);
        }
        out.push_str(&value(field));
        used = true;
        tail = &tail[end + 1..];
    }
    out.push_str(tail);
    Ok((out, used))
}

pub(crate) fn parse_template(value: &str) -> Result<Url, TemplateError> {
    if value.len() > 2048
        || value.trim() != value
        || value.chars().any(char::is_control)
        || value.contains('\\')
        || !valid_percent_encoding(value)
    {
        return Err(TemplateError);
    }
    // Url 会规范化空凭据、非标准 IPv4 和 Unicode 主机；先保留对原始 authority 的约束。
    let authority = value
        .split_once("://")
        .ok_or(TemplateError)?
        .1
        .split(['/', '?', '#'])
        .next()
        .ok_or(TemplateError)?;
    if !authority.is_ascii() || authority.contains(['@', '{', '}']) || authority.ends_with(':') {
        return Err(TemplateError);
    }
    let url = Url::parse(value).map_err(|_| TemplateError)?;
    if !valid_target(&url) {
        return Err(TemplateError);
    }
    let path = percent_decode_str(url.path())
        .decode_utf8()
        .map_err(|_| TemplateError)?;
    if !valid_slots(&path) {
        return Err(TemplateError);
    }
    for (key, value) in url.query_pairs() {
        if key.contains(['{', '}']) || !valid_slots(&value) {
            return Err(TemplateError);
        }
    }
    Ok(url)
}

/// 返回显式占位符要求的字段；封面对象缺少必需元数据时不生成误导性的回落地址。
pub(crate) fn required_fields(value: &str) -> Result<Vec<String>, TemplateError> {
    let url = parse_template(value)?;
    let mut fields = Vec::new();
    let mut collect = |field: &str| {
        if !fields.iter().any(|value| value == field) {
            fields.push(field.to_owned());
        }
        String::new()
    };
    let path = percent_decode_str(url.path())
        .decode_utf8()
        .map_err(|_| TemplateError)?;
    replace_slots(&path, &mut collect)?;
    for (_, value) in url.query_pairs() {
        replace_slots(&value, &mut collect)?;
    }
    Ok(fields)
}

pub(crate) fn expand_template(
    value: &str,
    fields: &TemplateValues,
) -> Result<String, TemplateError> {
    let mut url = parse_template(value)?;
    let path = url
        .path()
        .replace("%7b", "{")
        .replace("%7B", "{")
        .replace("%7d", "}")
        .replace("%7D", "}");
    let (path, mut used) = replace_slots(&path, |field| {
        utf8_percent_encode(fields.get(field).map_or("", String::as_str), PATH_VALUE).to_string()
    })?;
    url.set_path(&path);
    let mut pairs = Vec::new();
    for (key, value) in url.query_pairs() {
        let (value, found) = replace_slots(&value, |field| {
            fields.get(field).cloned().unwrap_or_default()
        })?;
        used |= found;
        pairs.push((key.into_owned(), value));
    }
    if !used {
        // 仅填地址时沿用 LrcAPI 的通用约定，绝不附加用户、请求头或音源密钥。
        for field in ["title", "artist", "album"] {
            if let Some(value) = fields.get(field).filter(|value| !value.is_empty())
                && !pairs.iter().any(|(key, _)| key == field)
            {
                pairs.push((field.into(), value.clone()));
            }
        }
    }
    url.set_query(None);
    if !pairs.is_empty() {
        url.query_pairs_mut().extend_pairs(pairs);
    }
    if !valid_target(&url) {
        return Err(TemplateError);
    }
    Ok(url.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 搬运旧版模板编码与单次替换用例() {
        let fields = [
            ("title", "歌名/{artist}&injected=1?#"),
            ("artist", "A + B"),
            ("album", "专辑"),
            ("id", "id/one"),
            ("source", "wy"),
        ]
        .into_iter()
        .map(|(key, value)| (key.into(), value.into()))
        .collect();
        for template in [
            "https://api.example/{id}?name={title}&singer={artist}",
            "https://api.example/%7bid%7d?name=%7Btitle%7D&singer={artist}",
        ] {
            let address = expand_template(template, &fields).unwrap();
            let url = Url::parse(&address).unwrap();
            assert_eq!(url.host_str(), Some("api.example"));
            assert_eq!(url.path(), "/id%2Fone");
            let pairs: BTreeMap<_, _> = url.query_pairs().into_owned().collect();
            assert_eq!(pairs.len(), 2);
            assert_eq!(pairs["name"], fields["title"]);
            assert_eq!(pairs["singer"], fields["artist"]);
            assert!(url.fragment().is_none());
        }
        let url =
            Url::parse(&expand_template("https://api.lrc.cx/cover?fixed=1", &fields).unwrap())
                .unwrap();
        let pairs: BTreeMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(pairs.len(), 4);
        assert_eq!(pairs["title"], fields["title"]);
        assert_eq!(pairs["artist"], fields["artist"]);
        assert_eq!(pairs["album"], "专辑");
    }

    #[test]
    fn 搬运旧版危险地址与未知占位符用例() {
        for template in [
            "http://127.0.0.1/a",
            "http://10.0.0.1/a",
            "http://[::1]/a",
            "file:///tmp/a",
            "https://user:password@api.example/a",
            "https://api.example:8080/a",
            "https://api.example/a#fragment",
            "https://{source}.example/a",
            "https://api.example/{unknown}",
            "https://api.example/a?{title}=x",
            "https://api.example/a?title={unknown}",
            "https://api.example/a?title=%GG",
            "https://api.example/{{title}}",
            "http://169.254.169.254/a",
            "http://100.64.0.1/a",
            "http://[2001:db8::1]/a",
            "https://@api.example/a",
            "http://2130706433/a",
            "http://api.example:/a",
            "https://api.example/a\n",
        ] {
            assert!(parse_template(template).is_err(), "错误接受 {template}");
        }
        assert!(parse_template("https://api.example:443/a?title={title}").is_ok());
        assert!(parse_template("https://8.8.8.8/a").is_ok());
    }
}
