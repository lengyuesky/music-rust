use std::{collections::HashMap, sync::Arc};

use axum::{
    Json,
    body::{Body, Bytes},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
};
use lxsc_plugin_sdk::{HostClient, HostError, ServiceContext};
use lxsc_proto::{ErrorCode, PluginError, host::User};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::{auth::Session, state::App};

pub type FnResult<T> = Result<T, FnError>;

#[derive(Debug)]
pub struct FnError {
    pub status: StatusCode,
    message: String,
    retry_after: Option<u64>,
}

impl FnError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            retry_after: None,
        }
    }
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }
    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "资源不存在或无权访问")
    }
    pub fn upstream(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_GATEWAY, message)
    }
    pub fn response(self, binary: bool) -> Response {
        let mut response = if binary {
            // 下载器不能把错误信封当作已下载文件，错误响应明确为空。
            let mut response = Response::new(Body::empty());
            *response.status_mut() = self.status;
            response
                .headers_mut()
                .insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
            response
        } else {
            envelope(
                self.status,
                self.status.as_u16(),
                &self.message,
                Value::Null,
            )
        };
        protect(&mut response);
        if let Some(seconds) = self.retry_after {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, seconds.to_string().parse().unwrap());
        }
        response
    }
    pub fn read(self) -> Self {
        if self.status == StatusCode::FORBIDDEN {
            Self::not_found()
        } else {
            self
        }
    }
    pub fn playback(error: HostError) -> Self {
        let unavailable = matches!(&error, HostError::Remote { error, .. } if error.code == ErrorCode::Unavailable);
        let mut result = Self::from(error);
        if unavailable {
            result.status = StatusCode::BAD_GATEWAY;
        }
        result
    }
}

impl From<HostError> for FnError {
    fn from(error: HostError) -> Self {
        let HostError::Remote { error, .. } = error else {
            return Self::upstream("无法调用宿主能力");
        };
        // 以稳定错误码而非宿主正文判断；不把可能含地址、关键词或上游密钥的消息回给客户端。
        let message = match error.code {
            ErrorCode::WrongCredentials => "用户名或密码错误",
            ErrorCode::Unauthorized => "INVALID TOKEN",
            ErrorCode::RateLimited => "请求过于频繁，请稍后重试",
            ErrorCode::Forbidden => "无权执行该操作",
            ErrorCode::Conflict => "歌单已更新，请刷新后重试",
            ErrorCode::NotFound => "资源不存在或无权访问",
            ErrorCode::BadRequest => "宿主拒绝了无效参数",
            ErrorCode::LimitExceeded => "超出数量或大小上限",
            ErrorCode::Busy => "服务繁忙，请稍后重试",
            ErrorCode::Timeout => "宿主调用超时",
            ErrorCode::Unavailable => "音乐资源暂不可用",
            ErrorCode::RangeNotSatisfiable => "下载范围无法满足",
            ErrorCode::Unsupported => "宿主不支持该能力",
            _ => "音乐服务调用失败",
        };
        let mut result = Self::new(
            StatusCode::from_u16(error.code.http_status()).unwrap(),
            message,
        );
        result.retry_after = error.retry_after_ms.map(|ms| ms.div_ceil(1000).max(1));
        if result.retry_after.is_none() {
            result.retry_after = match error.code {
                ErrorCode::RateLimited => Some(60),
                ErrorCode::Busy => Some(2),
                _ => None,
            };
        }
        result
    }
}

impl From<PluginError> for FnError {
    fn from(_: PluginError) -> Self {
        Self::upstream("宿主交付指令无效")
    }
}

fn envelope(status: StatusCode, code: u16, message: &str, data: Value) -> Response {
    let mut response =
        (status, Json(json!({"code":code,"msg":message,"data":data}))).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    protect(&mut response);
    response
}

pub fn success(data: Value) -> Response {
    envelope(StatusCode::OK, 0, "ok", data)
}

pub fn protect(response: &mut Response) {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
}

pub struct Call {
    pub app: Arc<App>,
    pub host: HostClient,
    pub context: ServiceContext,
    pub headers: HeaderMap,
    pub method: Method,
    pub path: String,
    pub body: Bytes,
    query: HashMap<String, String>,
    pub identity: Option<(User, [u8; 32], Session)>,
}

impl Call {
    pub fn new(app: Arc<App>, host: HostClient, context: ServiceContext, parts: Parts) -> Self {
        let mut query = HashMap::new();
        for (key, value) in
            url::form_urlencoded::parse(parts.uri.query().unwrap_or_default().as_bytes())
        {
            query
                .entry(key.into_owned())
                .or_insert_with(|| value.into_owned());
        }
        Self {
            app,
            host,
            context,
            headers: parts.headers,
            method: parts.method,
            path: parts.uri.path().into(),
            body: Bytes::new(),
            query,
            identity: None,
        }
    }
    pub fn query(&self, key: &str) -> &str {
        self.query.get(key).map(String::as_str).unwrap_or_default()
    }
    pub fn user(&self) -> &User {
        &self.identity.as_ref().expect("已认证路由").0
    }
    pub fn session_key(&self) -> [u8; 32] {
        self.identity.as_ref().expect("已认证路由").1
    }
    pub fn session(&self) -> &Session {
        &self.identity.as_ref().expect("已认证路由").2
    }
    pub fn allow_write(&self) -> FnResult<()> {
        let mut origins = self.headers.get_all(header::ORIGIN).iter();
        let first = origins.next();
        if origins.next().is_some()
            || first.is_some_and(|value| {
                !value
                    .to_str()
                    .is_ok_and(|origin| origin.eq_ignore_ascii_case(&self.context.origin))
            })
            || self
                .headers
                .get_all("sec-fetch-site")
                .iter()
                .any(|value| value == "cross-site")
        {
            return Err(FnError::new(StatusCode::FORBIDDEN, "拒绝跨站音乐请求"));
        }
        Ok(())
    }
    pub fn json<T: DeserializeOwned>(&self) -> FnResult<T> {
        let value = self
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok());
        if value
            .and_then(|value| value.parse::<mime::Mime>().ok())
            .is_none_or(|content_type| content_type.essence_str() != "application/json")
        {
            return Err(FnError::new(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "只接收 JSON 请求",
            ));
        }
        let limit = if self.path.contains("playlist/") {
            128 * 1024
        } else {
            64 * 1024
        };
        if self.body.len() > limit {
            return Err(FnError::bad_request("请求体超过大小上限"));
        }
        serde_json::from_slice(&self.body)
            .map_err(|_| FnError::bad_request("请求体必须是一个 JSON 对象"))
    }
    pub fn has_pagination(&self) -> bool {
        !self.query("page").is_empty() || !self.query("size").is_empty()
    }
    pub fn bounds(&self, total: usize, whole: bool) -> (usize, usize) {
        if self.query("size") == "-1" || whole && !self.has_pagination() {
            return (0, total);
        }
        let page = self
            .query("page")
            .parse::<usize>()
            .ok()
            .filter(|value| *value > 0)
            .unwrap_or(1);
        let size = self
            .query("size")
            .parse::<usize>()
            .ok()
            .filter(|value| *value > 0)
            .unwrap_or(100)
            .min(500);
        let start = page.saturating_sub(1).saturating_mul(size).min(total);
        (start, start.saturating_add(size).min(total))
    }
    pub fn paged(&self, mut items: Vec<Value>, whole: bool, fields: &[&str]) -> Response {
        let sort = sort_items(&mut items, self.query("sort"), fields);
        let total = items.len();
        let (start, end) = self.bounds(total, whole);
        success(json!({"list":&items[start..end],"total":total,"sort":sort}))
    }
}

pub fn sort_items(items: &mut [Value], requested: &str, fields: &[&str]) -> String {
    let (field, direction) = requested.split_once(',').unwrap_or((requested, ""));
    if !fields.contains(&field) || !matches!(direction, "" | "asc" | "desc") {
        return String::new();
    }
    let field = match field {
        "newTrackAddedAt" => "updatedAt",
        "name" if fields.contains(&"title") => "title",
        other => other,
    };
    items.sort_by(|a, b| {
        let order = match (a[field].as_str(), b[field].as_str()) {
            (Some(a), Some(b)) => a.cmp(b),
            _ => a[field]
                .as_i64()
                .unwrap_or_default()
                .cmp(&b[field].as_i64().unwrap_or_default()),
        };
        if direction == "desc" {
            order.reverse()
        } else {
            order
        }
    });
    requested.into()
}
