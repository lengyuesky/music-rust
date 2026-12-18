use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::validation::deserialize_present;
use crate::{
    Manifest, PROTOCOL_VERSION, PluginKind, ValidationError, validate_platform_id,
    validate_track_key,
};

pub type Settings = Map<String, Value>;
/// Unix 毫秒时间戳。持续时间不使用此类型。
pub type TimestampMs = i64;

/// JSON 空对象，并非 JSON `null` 或无正文的 HTTP 204。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Empty {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandshakeResponse {
    pub protocol: u32,
    pub id: String,
    pub version: String,
    pub kind: PluginKind,
}

impl From<&Manifest> for HandshakeResponse {
    fn from(manifest: &Manifest) -> Self {
        Self {
            protocol: manifest.protocol,
            id: manifest.id.clone(),
            version: manifest.version.clone(),
            kind: manifest.kind,
        }
    }
}

impl HandshakeResponse {
    pub fn validate_against(&self, manifest: &Manifest) -> Result<(), ValidationError> {
        if self.protocol != PROTOCOL_VERSION || self.protocol != manifest.protocol {
            return Err(ValidationError::new("protocol", "握手协议版本不一致"));
        }
        if self.id != manifest.id {
            return Err(ValidationError::new("id", "握手插件标识与清单不一致"));
        }
        if self.version != manifest.version {
            return Err(ValidationError::new("version", "握手插件版本与清单不一致"));
        }
        if self.kind != manifest.kind {
            return Err(ValidationError::new("kind", "握手插件类型与清单不一致"));
        }
        Ok(())
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigureRequest {
    pub settings: Settings,
    pub network: NetworkConfig,
}

impl fmt::Debug for ConfigureRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfigureRequest")
            .field("network", &self.network)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkConfig {
    pub proxy: Option<String>,
    pub allow_private: bool,
    pub max_concurrent: usize,
    pub timeout_ms: u64,
    pub max_body_bytes: usize,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            proxy: None,
            allow_private: false,
            max_concurrent: 8,
            timeout_ms: 60_000,
            max_body_bytes: 64 * 1024 * 1024,
        }
    }
}

impl fmt::Debug for NetworkConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NetworkConfig")
            .field("has_proxy", &self.proxy.is_some())
            .field("allow_private", &self.allow_private)
            .field("max_concurrent", &self.max_concurrent)
            .field("timeout_ms", &self.timeout_ms)
            .field("max_body_bytes", &self.max_body_bytes)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Quality {
    #[serde(rename = "128k")]
    K128,
    #[serde(rename = "192k")]
    K192,
    #[serde(rename = "320k")]
    K320,
    Flac,
    #[serde(alias = "hires")]
    Flac24bit,
    Master,
    Atmos,
    AtmosPlus,
    Dolby,
}

impl Quality {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::K128 => "128k",
            Self::K192 => "192k",
            Self::K320 => "320k",
            Self::Flac => "flac",
            Self::Flac24bit => "flac24bit",
            Self::Master => "master",
            Self::Atmos => "atmos",
            Self::AtmosPlus => "atmos_plus",
            Self::Dolby => "dolby",
        }
    }

    /// 同档音质的档次相等，不强行为平台特有档建立次序。
    pub const fn rank(self) -> u8 {
        match self {
            Self::K128 => 1,
            Self::K192 => 2,
            Self::K320 => 3,
            Self::Flac => 4,
            Self::Flac24bit => 5,
            Self::Master | Self::Atmos | Self::AtmosPlus | Self::Dolby => 6,
        }
    }
}

impl fmt::Display for Quality {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackArtist {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackAlbum {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Track {
    /// 平台插件不填，由宿主生成。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub platform: String,
    pub key: String,
    pub name: String,
    pub artists: Vec<TrackArtist>,
    pub album: Option<TrackAlbum>,
    pub duration_ms: u64,
    pub cover: Option<String>,
    pub qualities: Vec<Quality>,
    /// 透传的平台私有 JSON 值。显式 null 与未提供是两个状态。
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present"
    )]
    pub extra: Option<Value>,
}

impl Track {
    pub fn host_id(&self) -> String {
        format!("tr-{}-{}", self.platform, self.key)
    }

    /// 宿主向服务插件返回曲目前须去掉 `extra`。
    #[must_use]
    pub fn without_extra(mut self) -> Self {
        self.extra = None;
        self
    }

    pub fn validate(&self) -> Result<(), ValidationError> {
        if !validate_platform_id(&self.platform) {
            return Err(ValidationError::new("platform", "平台标识格式无效"));
        }
        if !validate_track_key(&self.key) {
            return Err(ValidationError::new("key", "平台曲目键格式无效"));
        }
        if self.artists.is_empty() {
            return Err(ValidationError::new("artists", "曲目至少要有一个歌手"));
        }
        if self.id.as_ref().is_some_and(|id| *id != self.host_id()) {
            return Err(ValidationError::new("id", "曲目标识与平台和曲目键不一致"));
        }
        Ok(())
    }

    pub fn validate_platform_result(&self) -> Result<(), ValidationError> {
        self.validate()?;
        if self.id.is_some() {
            return Err(ValidationError::new("id", "平台插件不得填写宿主标识"));
        }
        if self.extra.is_none() {
            return Err(ValidationError::new(
                "extra",
                "平台插件必须提供平台私有数据",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtistRef {
    pub platform: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    pub avatar: Option<String>,
    pub album_count: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumRef {
    pub platform: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    pub artist: String,
    pub artist_id: Option<String>,
    pub cover: Option<String>,
    pub publish_time: Option<TimestampMs>,
    pub track_count: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lyrics {
    /// 只有逐字歌词时，LRC 用空串表示。
    pub lyric: String,
    pub tlyric: Option<String>,
    pub rlyric: Option<String>,
    pub lxlyric: Option<String>,
}

impl Lyrics {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.lyric.is_empty() && self.lxlyric.as_deref().is_none_or(str::is_empty) {
            return Err(ValidationError::new("lyric", "LRC 与逐字歌词至少一项非空"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page<T> {
    pub items: Vec<T>,
    pub total: Option<u64>,
    pub has_more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Items<T> {
    pub items: Vec<T>,
}

/// 音源和平台的歌词、封面接口请求形状相同。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackMediaRequest {
    pub track: Track,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PicResponse {
    pub url: String,
}
