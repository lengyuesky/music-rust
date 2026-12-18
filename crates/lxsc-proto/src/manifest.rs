use std::collections::{BTreeMap, HashSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};

use crate::{
    PROTOCOL_VERSION, ValidationError, validate_entry_path, validate_field_key,
    validate_platform_id, validate_plugin_id, validate_root_path, validate_segment,
    validate_version,
};

pub const INDEX_VERSION: u32 = 1;
pub const PACKAGE_UNPACKED_MAX_BYTES: u64 = 256 * 1024 * 1024;
pub const LINUX_AMD64: &str = "linux-amd64";
pub const LINUX_ARM64: &str = "linux-arm64";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginKind {
    Source,
    Platform,
    Service,
}

impl PluginKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Platform => "platform",
            Self::Service => "service",
        }
    }

    pub const fn directory(self) -> &'static str {
        match self {
            Self::Source => "sources",
            Self::Platform => "platforms",
            Self::Service => "services",
        }
    }
}

impl fmt::Display for PluginKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub kind: PluginKind,
    pub protocol: u32,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    pub entry: BTreeMap<String, String>,
    #[serde(default)]
    pub settings: Vec<FieldSpec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceManifest>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<PlatformManifest>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<ServiceManifest>,
}

impl Manifest {
    /// 校验清单自身。目录身份、当前目标平台、文件存在性与挂载冲突由宿主校验。
    pub fn validate(&self) -> Result<(), ValidationError> {
        if !validate_plugin_id(&self.id) {
            return Err(ValidationError::new(
                "id",
                "插件标识格式无效或使用了保留字（host、web）",
            ));
        }
        if self.protocol != PROTOCOL_VERSION {
            return Err(ValidationError::new("protocol", "不支持的协议版本"));
        }
        if !validate_version(&self.version) {
            return Err(ValidationError::new("version", "插件版本不是有效的 SemVer"));
        }
        if self.entry.is_empty() {
            return Err(ValidationError::new("entry", "至少要提供一个目标平台入口"));
        }
        for (target, entry) in &self.entry {
            if !matches!(target.as_str(), LINUX_AMD64 | LINUX_ARM64) {
                return Err(ValidationError::new(
                    "entry",
                    "包含协议 v1 不支持的目标平台",
                ));
            }
            if !validate_entry_path(entry) {
                return Err(ValidationError::new(
                    format!("entry.{target}"),
                    "入口须指向包内相对文件",
                ));
            }
        }
        validate_fields(&self.settings, "settings")?;
        match (self.kind, &self.source, &self.platform, &self.service) {
            (PluginKind::Source, Some(source), None, None) => {
                source.validate().map_err(|e| e.at("source"))
            }
            (PluginKind::Platform, None, Some(platform), None) => {
                platform.validate().map_err(|e| e.at("platform"))
            }
            (PluginKind::Service, None, None, Some(service)) => {
                service.validate().map_err(|e| e.at("service"))
            }
            _ => Err(ValidationError::new("kind", "只能填写 kind 对应的一块清单")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldType {
    String,
    Secret,
    Number,
    Boolean,
    Select,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldOption {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldSpec {
    pub key: String,
    pub label: String,
    #[serde(rename = "type")]
    pub field_type: FieldType,
    pub required: bool,
    #[serde(default)]
    pub default: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<FieldOption>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<Number>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<Number>,
}

impl FieldSpec {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if !validate_field_key(&self.key) {
            return Err(ValidationError::new("key", "设置键格式无效"));
        }
        if self.options.is_some() && self.field_type != FieldType::Select {
            return Err(ValidationError::new("options", "仅选择字段可声明选项"));
        }
        if (self.min.is_some() || self.max.is_some()) && self.field_type != FieldType::Number {
            return Err(ValidationError::new("min/max", "仅数字字段可声明范围"));
        }
        if let (Some(min), Some(max)) = (&self.min, &self.max)
            && number_gt(min, max)
        {
            return Err(ValidationError::new("min", "最小值超过最大值"));
        }
        if let Some(options) = &self.options {
            let mut values = HashSet::new();
            if options.iter().any(|option| !values.insert(&option.value)) {
                return Err(ValidationError::new("options", "选项值不可重名"));
            }
        }
        if !self.default.is_null() {
            let valid = match self.field_type {
                FieldType::String | FieldType::Secret => self.default.is_string(),
                FieldType::Boolean => self.default.is_boolean(),
                FieldType::Number => match &self.default {
                    Value::Number(value) => {
                        self.min.as_ref().is_none_or(|min| !number_gt(min, value))
                            && self.max.as_ref().is_none_or(|max| !number_gt(value, max))
                    }
                    _ => false,
                },
                FieldType::Select => self.default.as_str().is_some_and(|value| {
                    self.options
                        .as_ref()
                        .is_some_and(|options| options.iter().any(|option| option.value == value))
                }),
            };
            if !valid {
                return Err(ValidationError::new("default", "默认值与字段描述不符"));
            }
        }
        Ok(())
    }
}

fn number_gt(left: &Number, right: &Number) -> bool {
    fn integer(value: &Number) -> Option<i128> {
        value
            .as_i64()
            .map(i128::from)
            .or_else(|| value.as_u64().map(i128::from))
    }
    match (integer(left), integer(right)) {
        (Some(left), Some(right)) => left > right,
        _ => left
            .as_f64()
            .zip(right.as_f64())
            .is_some_and(|(left, right)| left > right),
    }
}

fn validate_fields(fields: &[FieldSpec], path: &str) -> Result<(), ValidationError> {
    let mut keys = HashSet::new();
    for (index, field) in fields.iter().enumerate() {
        field
            .validate()
            .map_err(|e| e.at(format_args!("{path}[{index}]")))?;
        if !keys.insert(&field.key) {
            return Err(ValidationError::new(
                format!("{path}[{index}].key"),
                "字段键不可重名",
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceRole {
    Normal,
    Fallback,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceMode {
    Multiple,
    Single,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceManifest {
    pub role: SourceRole,
    pub instances: InstanceMode,
    pub instance: InstanceSpec,
}

impl SourceManifest {
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_fields(&self.instance.fields, "instance.fields")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceSpec {
    pub payload: Option<InstancePayload>,
    #[serde(default)]
    pub fields: Vec<FieldSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstancePayload {
    pub label: String,
    pub accept: Vec<String>,
    pub max_bytes: usize,
    pub url_import: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlatformCapability {
    #[serde(rename = "search.tracks")]
    SearchTracks,
    #[serde(rename = "search.artists")]
    SearchArtists,
    #[serde(rename = "search.albums")]
    SearchAlbums,
    Track,
    Boards,
    Songlists,
    Artist,
    #[serde(rename = "artist.albums")]
    ArtistAlbums,
    Album,
    Lyric,
    Pic,
    #[serde(rename = "songlist.tags")]
    SonglistTags,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformSpec {
    pub id: String,
    pub name: String,
    pub capabilities: Vec<PlatformCapability>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformManifest {
    pub platforms: Vec<PlatformSpec>,
}

impl PlatformManifest {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.platforms.is_empty() {
            return Err(ValidationError::new("platforms", "至少要声明一个平台"));
        }
        let mut ids = HashSet::new();
        for (index, platform) in self.platforms.iter().enumerate() {
            if !validate_platform_id(&platform.id) || !ids.insert(&platform.id) {
                return Err(ValidationError::new(
                    format!("platforms[{index}].id"),
                    "平台标识无效或重复",
                ));
            }
            let capabilities = &platform.capabilities;
            if !capabilities.contains(&PlatformCapability::SearchTracks)
                || !capabilities.contains(&PlatformCapability::Track)
            {
                return Err(ValidationError::new(
                    format!("platforms[{index}].capabilities"),
                    "必须声明 search.tracks 和 track",
                ));
            }
            let mut seen = HashSet::new();
            if capabilities.iter().any(|capability| {
                *capability != PlatformCapability::Unknown && !seen.insert(*capability)
            }) {
                return Err(ValidationError::new(
                    format!("platforms[{index}].capabilities"),
                    "能力不可重复",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceManifest {
    pub segment: String,
    #[serde(default)]
    pub root_paths: Vec<String>,
    pub label: String,
}

impl ServiceManifest {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if !validate_segment(&self.segment) {
            return Err(ValidationError::new("segment", "服务路径段格式无效"));
        }
        for (index, root) in self.root_paths.iter().enumerate() {
            if !validate_root_path(root) {
                return Err(ValidationError::new(
                    format!("rootPaths[{index}]"),
                    "无效的根挂载路径前缀",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginIndex {
    pub index: u32,
    pub plugins: Vec<IndexPlugin>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexPlugin {
    pub id: String,
    pub kind: PluginKind,
    pub name: String,
    pub description: String,
    pub versions: Vec<IndexVersion>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexVersion {
    pub version: String,
    pub protocol: u32,
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

impl PluginIndex {
    /// 索引可同时列出不同协议的版本；安装时再选兼容版本并校验下载内容的哈希。
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.index != INDEX_VERSION {
            return Err(ValidationError::new("index", "不支持的索引版本"));
        }
        let mut ids = HashSet::new();
        for (index, plugin) in self.plugins.iter().enumerate() {
            if !validate_plugin_id(&plugin.id) || !ids.insert(&plugin.id) {
                return Err(ValidationError::new(
                    format!("plugins[{index}].id"),
                    "插件标识无效或重复",
                ));
            }
            for (version_index, version) in plugin.versions.iter().enumerate() {
                if !validate_version(&version.version) {
                    return Err(ValidationError::new(
                        format!("plugins[{index}].versions[{version_index}].version"),
                        "插件版本不是有效的 SemVer",
                    ));
                }
                if !crate::validation::is_hex(&version.sha256, 64) {
                    return Err(ValidationError::new(
                        format!("plugins[{index}].versions[{version_index}].sha256"),
                        "SHA-256 必须是 64 位十六进制字符串",
                    ));
                }
            }
        }
        Ok(())
    }
}
