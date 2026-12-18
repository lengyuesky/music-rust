use std::net::IpAddr;

use anyhow::Result;
use axum::{
    Router,
    body::Body,
    extract::{FromRequestParts, OriginalUri, Request},
    http::{HeaderValue, Uri, request::Parts, uri::PathAndQuery},
    response::{IntoResponse, Response},
};
use lxsc_proto::{ErrorCode, PluginError, PluginKind, header};
use tower::ServiceExt as _;

use crate::{
    PluginContext, PluginResult,
    runtime::{self, PluginRoutes, WireError, WireResult, matches_token, unique_header},
};

/// 宿主验证过的客户端请求元数据。可直接作为 axum 处理函数的提取器。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceContext {
    pub mount: String,
    pub origin: String,
    pub client_ip: IpAddr,
    pub secure: bool,
    pub request_id: String,
}

impl<S: Send + Sync> FromRequestParts<S> for ServiceContext {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        parts.extensions.get::<Self>().cloned().ok_or_else(|| {
            WireError::new(ErrorCode::Internal, "缺少服务请求上下文").into_response()
        })
    }
}

pub async fn run_service(
    version: &str,
    router: impl FnOnce(PluginContext) -> Router,
) -> Result<()> {
    runtime::run(version, PluginKind::Service, |context| {
        PluginRoutes::Service(router(context))
    })
    .await
}

/// 交付已向宿主申请的音频票据，可指定下载的 Content-Disposition。
pub fn deliver_audio(ticket: &str, disposition: Option<&str>) -> PluginResult<Response> {
    let mut response = delivery(header::DELIVER, ticket)?;
    if let Some(disposition) = disposition {
        response
            .headers_mut()
            .insert(header::DELIVER_DISPOSITION, header_value(disposition)?);
    }
    Ok(response)
}

/// 交付已向宿主申请的封面票据。
pub fn deliver_cover(ticket: &str) -> PluginResult<Response> {
    delivery(header::DELIVER_COVER, ticket)
}

fn delivery(name: &'static str, ticket: &str) -> PluginResult<Response> {
    if ticket.is_empty() {
        return Err(PluginError::new(ErrorCode::BadRequest, "交付票据不能为空"));
    }
    let mut response = Response::new(Body::empty());
    response.headers_mut().insert(name, header_value(ticket)?);
    Ok(response)
}

fn header_value(value: &str) -> PluginResult<HeaderValue> {
    HeaderValue::from_str(value)
        .map_err(|_| PluginError::new(ErrorCode::BadRequest, "交付头不合法"))
}

fn has_prefix(path: &str, prefix: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

pub(crate) fn dispatch(api: Router, service: Router, token: std::sync::Arc<str>) -> Router {
    Router::new().fallback(move |mut request: Request| {
        let (api, service, token) = (api.clone(), service.clone(), token.clone());
        async move {
            if has_prefix(request.uri().path(), "/v1") {
                return api
                    .oneshot(request)
                    .await
                    .unwrap_or_else(|never| match never {});
            }
            match restore_client_request(&mut request, &token) {
                Ok(()) => service
                    .oneshot(request)
                    .await
                    .unwrap_or_else(|never| match never {}),
                Err(error) => error.into_response(),
            }
        }
    })
}

fn restore_client_request(request: &mut Request, token: &str) -> WireResult<()> {
    let headers = request.headers();
    if !unique_header(headers, header::TOKEN).is_some_and(|value| matches_token(value, token)) {
        return Err(WireError::unauthorized());
    }
    let required = |name| {
        unique_header(headers, name)
            .ok_or_else(|| WireError::new(ErrorCode::BadRequest, "服务转发头缺失或不合法"))
    };
    let context = ServiceContext {
        mount: required(header::MOUNT)?.into(),
        origin: required(header::ORIGIN)?.into(),
        client_ip: required(header::CLIENT_IP)?
            .parse()
            .map_err(|_| WireError::new(ErrorCode::BadRequest, "客户端 IP 不合法"))?,
        secure: match required(header::SECURE)? {
            "1" => true,
            "0" => false,
            _ => return Err(WireError::new(ErrorCode::BadRequest, "HTTPS 标记不合法")),
        },
        request_id: required(header::REQUEST_ID)?.into(),
    };
    let uri = request.uri();
    if uri
        .path()
        .strip_prefix("/_c")
        .is_some_and(|path| has_prefix(path, "/v1") || has_prefix(path, "/_c"))
    {
        let mut parts = uri.clone().into_parts();
        let suffix = uri.path_and_query().expect("入站请求有路径").as_str();
        parts.path_and_query = Some(
            suffix[3..]
                .parse::<PathAndQuery>()
                .map_err(|_| WireError::new(ErrorCode::BadRequest, "转发路径不合法"))?,
        );
        *request.uri_mut() = Uri::from_parts(parts)
            .map_err(|_| WireError::new(ErrorCode::BadRequest, "转发 URI 不合法"))?;
    }
    request.headers_mut().remove(header::TOKEN);
    request.extensions_mut().remove::<OriginalUri>();
    request.extensions_mut().insert(context);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 交付响应仅带指令() {
        let response = deliver_audio("ticket", Some("attachment; filename*=UTF-8''foo")).unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()[header::DELIVER], "ticket");
        assert_eq!(
            response.headers()[header::DELIVER_DISPOSITION],
            "attachment; filename*=UTF-8''foo"
        );
        assert!(deliver_cover("bad\nheader").is_err());
    }
}
