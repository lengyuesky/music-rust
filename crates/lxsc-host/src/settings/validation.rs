//! 设置写入与曲库展开共用同一个模板解析器，连接时仍由安全出站客户端逐跳检查。

use crate::template::{parse_template, valid_percent_encoding};
use url::Url;

/// 镜像以路径前缀拼接完整的上游地址。私网许可由下载时的出站策略决定。
pub(super) fn normalize_plugin_mirror(value: &str) -> Result<String, &'static str> {
    const INVALID: &str = "请填写有效的 HTTP(S) 镜像前缀，地址不能包含凭据、查询参数或片段";
    let value = value.trim();
    if value.len() > 2048
        || value.contains(['\\', '?', '#', '{', '}'])
        || value.chars().any(|c| c.is_control() || c.is_whitespace())
        || !valid_percent_encoding(value)
    {
        return Err(INVALID);
    }
    // URL 解析器会自动修复缺失的斜杠、空凭据和空端口，先检查原始地址。
    let (scheme, rest) = value.split_once("://").ok_or(INVALID)?;
    let authority = rest.split('/').next().unwrap_or_default();
    if !(scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
        || authority.is_empty()
        || authority.contains('@')
        || authority.ends_with(':')
    {
        return Err(INVALID);
    }
    let url = Url::parse(value).map_err(|_| INVALID)?;
    if !url.has_host() || url.port() == Some(0) {
        return Err(INVALID);
    }
    let prefix = format!("{}/", url.as_str().trim_end_matches('/'));
    if prefix.len() > 2048 {
        return Err("镜像地址最长为 2048 字节");
    }
    Ok(prefix)
}

pub(super) fn validate_template(value: &str) -> Result<(), &'static str> {
    if value.is_empty() {
        return Ok(());
    }
    parse_template(value).map(|_| ()).map_err(|_| {
        "必须为空串或公网标准端口 HTTP(S) 模板；占位符仅支持 title、artist、album、id、source、trackId、duration，且只能位于路径或查询值"
    })
}
