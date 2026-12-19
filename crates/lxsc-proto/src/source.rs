//! 规范第 5 节：音源实例的装载、取链和补充元数据。

use std::fmt;

use serde::{Deserialize, Serialize};

pub use crate::{
    InstanceMode, InstancePayload, InstanceSpec, PicResponse, SourceManifest, SourceRole,
};
use crate::{
    Lyrics, Quality, Settings, Track, TrackMediaRequest, ValidationError, base64_decoded_len,
    validate_platform_id,
};

pub const MUSIC_URL_MAX_BYTES: usize = 2048;

/// 规范 5.5：取链错误可在 `reason` 中附带的细分原因。宿主只保留这些机器类别，
/// 用于诊断事件与测试提示；其它取值一律丢弃，不影响按 `code` 的调度处理。
pub mod reason {
    /// 上游域名解析到私网或保留地址，被出站安全策略拦截（常见于代理的 fake-ip）。
    pub const PRIVATE_ADDRESS: &str = "private_address";
    /// 上游服务明确表示暂停、熔断或暂时不可用。
    pub const SERVICE_UNAVAILABLE: &str = "service_unavailable";
    /// 上游账户调用额度已用尽。
    pub const QUOTA_EXHAUSTED: &str = "quota_exhausted";

    pub const ALL: [&str; 3] = [PRIVATE_ADDRESS, SERVICE_UNAVAILABLE, QUOTA_EXHAUSTED];

    /// 返回白名单中的同一静态字符串，便于调用方不再持有插件提供的原值。
    pub fn known(value: &str) -> Option<&'static str> {
        ALL.into_iter().find(|known| *known == value)
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadInstanceRequest {
    #[serde(rename = "payloadB64", skip_serializing_if = "Option::is_none")]
    pub payload_b64: Option<String>,
    pub fields: Settings,
}

impl fmt::Debug for LoadInstanceRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoadInstanceRequest")
            .field("has_payload", &self.payload_b64.is_some())
            .finish_non_exhaustive()
    }
}

impl LoadInstanceRequest {
    pub fn validate_payload(&self, spec: &InstanceSpec) -> Result<(), ValidationError> {
        match (self.payload_b64.as_deref(), &spec.payload) {
            (None, None) => Ok(()),
            (Some(data), Some(spec)) => {
                let bytes = base64_decoded_len(data)
                    .ok_or_else(|| ValidationError::new("payloadB64", "实例主体不是标准 Base64"))?;
                if bytes > spec.max_bytes {
                    return Err(ValidationError::new("payloadB64", "实例主体超出大小上限"));
                }
                Ok(())
            }
            (Some(_), None) => Err(ValidationError::new("payloadB64", "清单不接受实例主体")),
            (None, Some(_)) => Err(ValidationError::new("payloadB64", "缺少清单要求的实例主体")),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SourceAction {
    MusicUrl,
    Lyric,
    Pic,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceCapability {
    pub platform: String,
    pub actions: Vec<SourceAction>,
    #[serde(default)]
    pub qualities: Vec<Quality>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadInstanceResponse {
    #[serde(default)]
    pub meta: InstanceMeta,
    pub capabilities: Vec<InstanceCapability>,
}

impl LoadInstanceResponse {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.capabilities.is_empty() {
            return Err(ValidationError::new("capabilities", "实例至少提供一项能力"));
        }
        for (index, capability) in self.capabilities.iter().enumerate() {
            if !validate_platform_id(&capability.platform) {
                return Err(ValidationError::new(
                    format!("capabilities[{index}].platform"),
                    "平台标识格式无效",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MusicUrlRequest {
    pub track: Track,
    pub quality: Quality,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MusicUrlResponse {
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<Quality>,
}

impl MusicUrlResponse {
    /// 检查协议规定的长度和地址形状。完整 URL 解析、密钥检查和公网限制由宿主执行。
    pub fn validate(&self) -> Result<(), ValidationError> {
        let error = || ValidationError::new("url", "播放地址须为不超过 2048 字节的 HTTP(S) URL");
        if self.url.len() > MUSIC_URL_MAX_BYTES
            || self.url.contains('\\')
            || self
                .url
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(error());
        }
        let (scheme, rest) = self.url.split_once("://").ok_or_else(error)?;
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            return Err(error());
        }
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        let host_port = authority.rsplit('@').next().unwrap_or_default();
        if host_port.is_empty() || host_port.starts_with(':') {
            return Err(error());
        }
        Ok(())
    }
}

pub type LyricRequest = TrackMediaRequest;
pub type LyricResponse = Lyrics;
pub type PicRequest = TrackMediaRequest;
