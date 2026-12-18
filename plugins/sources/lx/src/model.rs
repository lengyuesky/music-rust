use std::collections::{BTreeMap, HashMap};

use lxsc_jsrt::{GateConfig, JsException};
use lxsc_plugin_sdk::{
    PluginResult,
    proto::{
        ErrorCode, PluginError, Quality, Settings, Track,
        source::{InstanceMeta, SourceAction},
        validate_platform_id,
    },
};
use serde_json::{Map, Value};

use crate::load_failed;

pub(crate) struct Capability {
    pub actions: Vec<SourceAction>,
    pub qualities: Vec<Quality>,
    /// 协议音质 -> 脚本声明的原始名字，例如 flac24bit -> hires。
    pub names: HashMap<Quality, String>,
}

pub(crate) fn gate_config(settings: &Settings) -> GateConfig {
    fn number(settings: &Settings, key: &str, default: usize, min: usize, max: usize) -> usize {
        settings
            .get(key)
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
            .map_or(default, |v| {
                v.clamp(min as f64, max as f64).trunc() as usize
            })
    }
    GateConfig {
        max_running: number(settings, "maxJsConcurrent", 16, 1, 256),
        max_queued: number(settings, "maxJsQueued", 128, 0, 8192),
    }
}

pub(crate) fn parse_meta(script: &str) -> InstanceMeta {
    let script = script.trim_start_matches('\u{feff}');
    let head = &script[..script.floor_char_boundary(script.len().min(4000))];
    let mut meta = InstanceMeta::default();
    let mut block = false;
    for line in head.lines() {
        let line = line.trim();
        let text = if block {
            line.strip_prefix('*').unwrap_or(line)
        } else if let Some(text) = line.strip_prefix("//") {
            text
        } else if let Some(text) = line.strip_prefix("/*") {
            block = true;
            text.trim_start_matches('*')
        } else if line.is_empty() {
            continue;
        } else {
            break;
        };
        let end = text.find("*/");
        let text = end.map_or(text, |end| &text[..end]).trim();
        if let Some(text) = text.strip_prefix('@')
            && let Some((key, value)) = text.split_once(char::is_whitespace)
        {
            let value = value.trim();
            if !value.is_empty() {
                let field = match key {
                    "name" => Some(&mut meta.name),
                    "description" => Some(&mut meta.description),
                    "version" => Some(&mut meta.version),
                    "author" => Some(&mut meta.author),
                    "homepage" => Some(&mut meta.homepage),
                    _ => None,
                };
                if let Some(field) = field
                    && field.is_none()
                {
                    *field = Some(value.into());
                }
            }
        }
        if end.is_some() || line == "*/" {
            block = false;
        }
    }
    meta
}

pub(crate) fn parse_capabilities(inited: &Value) -> PluginResult<BTreeMap<String, Capability>> {
    let sources = inited
        .get("sources")
        .and_then(Value::as_object)
        .ok_or_else(|| load_failed("inited 数据缺少 sources 对象"))?;
    let mut capabilities = BTreeMap::new();
    for (platform, value) in sources {
        if platform == "local" || !validate_platform_id(platform) {
            continue;
        }
        if let Some(capability) = parse_capability(value) {
            capabilities.insert(platform.clone(), capability);
        }
    }
    if capabilities.is_empty() {
        return Err(load_failed("脚本未声明任何有效的平台能力"));
    }
    Ok(capabilities)
}

fn parse_capability(value: &Value) -> Option<Capability> {
    let (actions, qualitys) = match value {
        Value::Array(qualitys) => (vec![SourceAction::MusicUrl], strings(qualitys)?),
        Value::Object(object) => {
            if let Some(value) = object.get("type")
                && !value.is_null()
                && !matches!(value.as_str(), Some("music" | ""))
            {
                return None;
            }
            let raw_actions = match object.get("actions") {
                Some(Value::Array(actions)) => strings(actions)?,
                None | Some(Value::Null) => Vec::new(),
                _ => return None,
            };
            let mut actions = Vec::new();
            if raw_actions.is_empty() {
                actions.push(SourceAction::MusicUrl);
            }
            for raw in raw_actions {
                let action = match raw {
                    "musicUrl" => SourceAction::MusicUrl,
                    "lyric" => SourceAction::Lyric,
                    "pic" => SourceAction::Pic,
                    _ => continue,
                };
                if !actions.contains(&action) {
                    actions.push(action);
                }
            }
            if actions.is_empty() {
                return None;
            }
            let qualitys = match object.get("qualitys").or_else(|| object.get("qualities")) {
                Some(Value::Array(qualitys)) => strings(qualitys)?,
                None | Some(Value::Null) => Vec::new(),
                _ => return None,
            };
            (actions, qualitys)
        }
        _ => return None,
    };
    let mut names = HashMap::new();
    for raw in qualitys {
        if let Ok(quality) = serde_json::from_value::<Quality>(Value::String(raw.into()))
            && (raw == quality.as_str() || !names.contains_key(&quality))
        {
            names.insert(quality, raw.into());
        }
    }
    if names.is_empty() && actions.contains(&SourceAction::MusicUrl) {
        names.extend([
            (Quality::K128, "128k".into()),
            (Quality::K320, "320k".into()),
        ]);
    }
    let mut qualities = names.keys().copied().collect::<Vec<_>>();
    qualities.sort_by_key(|quality| (quality.rank(), quality.as_str()));
    Some(Capability {
        actions,
        qualities,
        names,
    })
}

fn strings(values: &[Value]) -> Option<Vec<&str>> {
    values.iter().map(Value::as_str).collect()
}

/// extra 的最低兼容形状是 source 与平台一致，并包含字符串/数字 songmid 或 hash。
/// 缺失、null、嵌套结构或不匹配的平台返回 bad_request，不猜测也不合成平台私有标识。
pub(crate) fn music_info(track: &Track) -> PluginResult<Value> {
    let bad = || {
        PluginError::new(
            ErrorCode::BadRequest,
            "track.extra 必须是 source 匹配且含 songmid 或 hash 的洛雪扁平 musicInfo",
        )
    };
    track
        .validate()
        .map_err(|_| PluginError::new(ErrorCode::BadRequest, "曲目对象不符合插件协议"))?;
    let extra = track
        .extra
        .as_ref()
        .and_then(Value::as_object)
        .ok_or_else(bad)?;
    if extra.get("source").and_then(Value::as_str) != Some(track.platform.as_str()) {
        return Err(bad());
    }
    if !["songmid", "hash"].iter().any(|key| {
        extra
            .get(*key)
            .is_some_and(|v| (v.is_string() || v.is_number()) && !text(Some(v)).is_empty())
    }) {
        return Err(bad());
    }
    let mut meta = Map::new();
    for (target, source) in [
        ("songId", "songmid"),
        ("albumName", "albumName"),
        ("albumId", "albumId"),
    ] {
        meta.insert(target.into(), Value::String(text(extra.get(source))));
    }
    let mut image = text(extra.get("img"));
    if image.is_empty() {
        image = text(extra.get("picUrl"));
    }
    meta.insert("picUrl".into(), Value::String(image));
    let hash = text(extra.get("hash"));
    if !hash.is_empty() {
        meta.insert("hash".into(), Value::String(hash));
    }
    for key in ["strMediaMid", "albumMid", "copyrightId", "lrcUrl"] {
        if let Some(value) = extra.get(key) {
            meta.insert(key.into(), value.clone());
        }
    }
    for (target, source) in [("qualitys", "types"), ("_qualitys", "_types")] {
        if let Some(value) = extra.get(source) {
            meta.insert(target.into(), value.clone());
        }
    }
    let mut info = extra.clone();
    info.insert("meta".into(), Value::Object(meta));
    info.insert(
        "id".into(),
        Value::String(track.id.clone().unwrap_or_else(|| track.host_id())),
    );
    Ok(Value::Object(info))
}

fn text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(value)) => value.clone(),
        Some(Value::Number(value)) => {
            if let Some(value) = value.as_i64() {
                value.to_string()
            } else if let Some(value) = value.as_u64() {
                value.to_string()
            } else {
                value.as_f64().map(|v| v.to_string()).unwrap_or_default()
            }
        }
        Some(value) => value.to_string(),
    }
}

pub(crate) fn classify_error(error: JsException) -> PluginError {
    let code = match error.code.as_deref() {
        Some("ENOQUALITY" | "UNSUPPORTED_QUALITY") => ErrorCode::NoQuality,
        Some("EAUTH" | "EUNAUTHORIZED") => ErrorCode::Auth,
        Some("ERATELIMIT" | "RATE_LIMITED") => ErrorCode::RateLimited,
        Some("EINVALIDRESPONSE") => ErrorCode::InvalidResponse,
        Some("EBUSY") => ErrorCode::Busy,
        Some("ETIMEDOUT") => ErrorCode::Timeout,
        Some("ENOENT" | "NOT_FOUND") => ErrorCode::NotFound,
        // ENOTFOUND 是 HTTP 的 DNS 错误，ECANCELED 是脚本自己中止 HTTP；均不冒充曲目缺失。
        _ => ErrorCode::Upstream,
    };
    let message = match code {
        ErrorCode::NoQuality => "音源不提供所请求的音质",
        ErrorCode::Auth => "音源认证失效",
        ErrorCode::RateLimited => "音源被上游限流",
        ErrorCode::InvalidResponse => "音源返回内容不合格",
        ErrorCode::Busy => "音源繁忙",
        ErrorCode::Timeout => "音源请求超时",
        ErrorCode::NotFound => "音源找不到该曲目",
        _ => "音源上游出错",
    };
    let mut output = PluginError::new(code, message);
    if output.code == ErrorCode::RateLimited {
        output.retry_after_ms = Some(error.retry_after.unwrap_or(1).clamp(1, 300) as u64 * 1000);
    }
    output
}
