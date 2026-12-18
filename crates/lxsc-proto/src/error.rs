use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

macro_rules! define_error_codes {
    ($($variant:ident => ($wire:literal, $status:literal)),+ $(,)?) => {
        /// 未识别的错误码原样保留，收到后按 `Internal` 处理。
        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        pub enum ErrorCode {
            $($variant,)+
            Unknown(String),
        }

        impl ErrorCode {
            pub fn as_str(&self) -> &str {
                match self {
                    $(Self::$variant => $wire,)+
                    Self::Unknown(value) => value,
                }
            }

            pub fn http_status(&self) -> u16 {
                match self {
                    $(Self::$variant => $status,)+
                    Self::Unknown(_) => 500,
                }
            }

            fn known(value: &str) -> Option<Self> {
                match value {
                    $($wire => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

define_error_codes! {
    BadRequest => ("bad_request", 400),
    Unauthorized => ("unauthorized", 401),
    NotFound => ("not_found", 404),
    Unsupported => ("unsupported", 404),
    Timeout => ("timeout", 504),
    Busy => ("busy", 503),
    Internal => ("internal", 500),
    NoQuality => ("no_quality", 404),
    Auth => ("auth", 403),
    RateLimited => ("rate_limited", 429),
    Upstream => ("upstream", 502),
    InvalidResponse => ("invalid_response", 502),
    LoadFailed => ("load_failed", 422),
    InstanceNotLoaded => ("instance_not_loaded", 409),
    WrongCredentials => ("wrong_credentials", 401),
    Forbidden => ("forbidden", 403),
    Conflict => ("conflict", 409),
    LimitExceeded => ("limit_exceeded", 422),
    Unavailable => ("unavailable", 503),
    RangeNotSatisfiable => ("range_not_satisfiable", 416),
}

impl ErrorCode {
    /// 8.6 对播放准备接口单独规定 `unavailable` 为 502；其余接口沿用第 8 节的 503。
    pub fn playback_prepare_http_status(&self) -> u16 {
        match self {
            Self::Unavailable => 502,
            code => code.http_status(),
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<String> for ErrorCode {
    fn from(value: String) -> Self {
        Self::known(&value).unwrap_or(Self::Unknown(value))
    }
}

impl From<&str> for ErrorCode {
    fn from(value: &str) -> Self {
        Self::known(value).unwrap_or_else(|| Self::Unknown(value.to_owned()))
    }
}

impl Serialize for ErrorCode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ErrorCode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self::from)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginError {
    pub code: ErrorCode,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
    /// 细分原因只供日志使用；允许未来协议增加新字符串。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl PluginError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retry_after_ms: None,
            reason: None,
        }
    }
}

impl fmt::Display for PluginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for PluginError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorResponse {
    pub error: PluginError,
}

impl From<PluginError> for ErrorResponse {
    fn from(error: PluginError) -> Self {
        Self { error }
    }
}
