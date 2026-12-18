use axum::{
    body::Body,
    http::{HeaderValue, Method, StatusCode, header},
    response::Response,
};
use lxsc_plugin_sdk::HostError;
use lxsc_proto::{ErrorCode, PluginError};
use serde_json::{Value, json};

use crate::params::Params;

pub(crate) type ApiResult<T> = Result<T, ApiError>;

pub(crate) struct ApiError {
    pub code: u16,
    pub message: String,
    pub status: StatusCode,
    pub retry_ms: Option<u64>,
}

impl ApiError {
    pub fn new(code: u16, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            status: StatusCode::OK,
            retry_ms: None,
        }
    }

    pub fn missing(key: &str) -> Self {
        Self::new(10, format!("缺少必填参数：{key}"))
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(10, message)
    }

    pub fn not_found() -> Self {
        Self::new(70, "对象不存在或资源标识无效")
    }

    pub fn forbidden() -> Self {
        Self::new(50, "无权执行此操作")
    }

    pub fn credentials() -> Self {
        Self::new(40, "用户名、口令或 API 密钥不正确")
    }

    pub fn upstream() -> Self {
        let mut error = Self::new(0, "暂时无法调用宿主，请稍后重试");
        error.status = StatusCode::BAD_GATEWAY;
        error
    }
}

impl From<PluginError> for ApiError {
    fn from(error: PluginError) -> Self {
        Self::from(HostError::Remote {
            status: StatusCode::from_u16(error.code.http_status())
                .unwrap_or(StatusCode::BAD_GATEWAY),
            error,
        })
    }
}

impl From<HostError> for ApiError {
    fn from(value: HostError) -> Self {
        let HostError::Remote { status, error } = value else {
            return Self::upstream();
        };
        let mut result = match error.code {
            ErrorCode::WrongCredentials | ErrorCode::Unauthorized | ErrorCode::Auth => {
                Self::credentials()
            }
            ErrorCode::Forbidden => Self::forbidden(),
            ErrorCode::NotFound => Self::not_found(),
            ErrorCode::BadRequest => Self::invalid(error.message),
            ErrorCode::RateLimited => {
                let mut result = Self::new(0, "认证或上游请求过于频繁，请稍后重试");
                result.status = StatusCode::TOO_MANY_REQUESTS;
                result.retry_ms = Some(error.retry_after_ms.unwrap_or(60_000));
                result
            }
            ErrorCode::Busy | ErrorCode::Unavailable | ErrorCode::Timeout => {
                let mut result = Self::new(0, "资源暂时不可用，请稍后重试");
                result.status = status;
                result.retry_ms = Some(error.retry_after_ms.unwrap_or(2_000));
                result
            }
            ErrorCode::RangeNotSatisfiable => {
                let mut result = Self::new(0, "请求的字节范围无法满足，请重新开始下载");
                result.status = StatusCode::RANGE_NOT_SATISFIABLE;
                result
            }
            ErrorCode::Conflict => Self::new(0, "歌单已被其他请求修改，请刷新后重试"),
            ErrorCode::LimitExceeded => Self::new(0, "超过宿主允许的数量或大小上限"),
            _ => Self::new(0, "宿主暂时无法完成请求"),
        };
        if result.retry_ms.is_none() {
            result.retry_ms = error.retry_after_ms;
        }
        result
    }
}

pub(crate) struct Payload {
    pub name: &'static str,
    pub value: Value,
}

impl Payload {
    pub fn new(name: &'static str, value: Value) -> Self {
        Self { name, value }
    }

    pub fn empty() -> Self {
        Self::new("", Value::Null)
    }
}

#[derive(Clone)]
pub(crate) enum Format {
    Xml,
    Json,
    Jsonp(String),
}

impl Format {
    pub fn parse(params: &Params) -> ApiResult<Self> {
        match params.get("f").to_ascii_lowercase().as_str() {
            "json" => Ok(Self::Json),
            "jsonp" => {
                let callback = match params.get("callback") {
                    "" => "callback",
                    other => other,
                };
                if callback.len() > 200 || !callback.split('.').all(valid_identifier) {
                    return Err(ApiError::invalid(
                        "JSONP callback 必须是合法标识符或点分成员名",
                    ));
                }
                Ok(Self::Jsonp(callback.into()))
            }
            _ => Ok(Self::Xml),
        }
    }

    pub fn response(&self, version: &str, method: &Method, result: ApiResult<Payload>) -> Response {
        let mut root = json!({
            "status": "ok", "version": "1.16.1", "type": "lxsc",
            "serverVersion": version, "openSubsonic": true
        });
        let mut status = StatusCode::OK;
        let mut retry_ms = None;
        match result {
            Ok(payload) if !payload.name.is_empty() => root[payload.name] = payload.value,
            Ok(_) => {}
            Err(error) => {
                status = error.status;
                retry_ms = error.retry_ms;
                if method == Method::HEAD && status == StatusCode::OK {
                    status = match error.code {
                        10 | 20 | 30 | 43 => StatusCode::BAD_REQUEST,
                        40 | 41 | 44 => StatusCode::UNAUTHORIZED,
                        50 => StatusCode::FORBIDDEN,
                        70 => StatusCode::NOT_FOUND,
                        _ => StatusCode::BAD_GATEWAY,
                    };
                }
                root["status"] = json!("failed");
                root["error"] = json!({"code": error.code, "message": error.message});
            }
        }
        let (body, content_type) = match self {
            Self::Xml => {
                root["xmlns"] = json!("http://subsonic.org/restapi");
                let mut body = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
                xml(&mut body, "subsonic-response", &root);
                (body, "application/xml; charset=utf-8")
            }
            Self::Json => (
                json!({"subsonic-response": root}).to_string(),
                "application/json; charset=utf-8",
            ),
            Self::Jsonp(callback) => {
                // JSON 的脚本特殊字符也转义，避免嵌入 HTML 时提前关闭 script。
                let encoded = json!({"subsonic-response": root})
                    .to_string()
                    .replace('<', "\\u003c")
                    .replace('>', "\\u003e")
                    .replace('&', "\\u0026")
                    .replace('\u{2028}', "\\u2028")
                    .replace('\u{2029}', "\\u2029");
                (
                    format!("{callback}({encoded});"),
                    "application/javascript; charset=utf-8",
                )
            }
        };
        let length = body.len();
        let mut response = Response::new(if method == Method::HEAD {
            Body::empty()
        } else {
            Body::from(body)
        });
        *response.status_mut() = status;
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response.headers_mut().insert(
            "x-content-type-options",
            HeaderValue::from_static("nosniff"),
        );
        if method != Method::HEAD {
            response
                .headers_mut()
                .insert(header::CONTENT_LENGTH, HeaderValue::from(length));
        }
        if let Some(ms) = retry_ms {
            let seconds = ms.div_ceil(1_000).max(1);
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(seconds));
        }
        response
    }
}

fn valid_identifier(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || matches!(byte, b'_' | b'$'))
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$'))
}

fn escape(output: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            '\'' => output.push_str("&apos;"),
            '\n' => output.push_str("&#10;"),
            '\r' => output.push_str("&#13;"),
            '\t' => output.push_str("&#9;"),
            ch if ch < ' ' || matches!(ch, '\u{fffe}' | '\u{ffff}') => output.push('\u{fffd}'),
            ch => output.push(ch),
        }
    }
}

fn scalar(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        _ => value.to_string(),
    }
}

/// Subsonic 的 Child 标量是属性，歌词 value 是文本，Info 的文字字段是子元素。
fn xml(output: &mut String, name: &str, value: &Value) {
    match value {
        Value::Array(items) => {
            for item in items {
                xml(output, name, item);
            }
        }
        Value::Object(fields) => {
            output.push('<');
            output.push_str(name);
            let info = matches!(
                name,
                "artistInfo" | "artistInfo2" | "albumInfo" | "albumInfo2"
            );
            for (key, value) in fields {
                if !info
                    && key != "value"
                    && !value.is_null()
                    && !value.is_array()
                    && !value.is_object()
                {
                    output.push(' ');
                    output.push_str(key);
                    output.push_str("=\"");
                    escape(output, &scalar(value));
                    output.push('"');
                }
            }
            let children = fields
                .iter()
                .filter(|(key, value)| {
                    !value.is_null()
                        && (info || *key == "value" || value.is_array() || value.is_object())
                })
                .collect::<Vec<_>>();
            if children.is_empty() {
                output.push_str("/>");
                return;
            }
            output.push('>');
            for (key, value) in children {
                if key == "value" {
                    escape(output, &scalar(value));
                } else {
                    xml(output, key, value);
                }
            }
            output.push_str("</");
            output.push_str(name);
            output.push('>');
        }
        Value::Null => {}
        value => {
            output.push('<');
            output.push_str(name);
            output.push('>');
            escape(output, &scalar(value));
            output.push_str("</");
            output.push_str(name);
            output.push('>');
        }
    }
}
