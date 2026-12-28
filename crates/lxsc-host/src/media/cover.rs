//! 封面票据交付以及 Web 共用的图片响应：权限、管理员交付方式、HEAD、条件请求和缓存头。

use axum::{
    body::Body,
    response::{IntoResponse, Response},
};
use http::{HeaderMap, HeaderValue, Method, StatusCode, header as h};
use lxsc_outbound::Bytes;
use lxsc_proto::host::CoverTarget;
use tokio::sync::OwnedSemaphorePermit;

use crate::{
    AppState,
    coverart::{self, CoverError, CoverImage, ImageOrigin, ResolvedCover},
    settings::DeliveryMode,
};

use super::DeliveryRequest;

#[cfg(test)]
#[path = "cover_tests.rs"]
mod tests;

pub(crate) async fn deliver_cover(state: &AppState, request: DeliveryRequest) -> Response {
    let prepared = match state
        .covers
        .consume_ticket(&request.client_request.plugin_id, &request.ticket)
    {
        Ok(request) => request,
        Err(_) => {
            return (
                StatusCode::BAD_GATEWAY,
                [(h::CACHE_CONTROL, "no-store")],
                "封面票据无效或已过期",
            )
                .into_response();
        }
    };
    let method = &request.client_request.method;
    if !matches!(*method, Method::GET | Method::HEAD | Method::POST) {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(h::ALLOW, "GET, HEAD, POST")],
        )
            .into_response();
    }
    match cover_response(
        state,
        prepared.user_id,
        &prepared.target,
        prepared.size,
        method,
        &request.client_request.headers,
        request.disposition,
    )
    .await
    {
        Ok(response) => response,
        Err(error) => crate::hostapi::ApiError::from(error).into_response(),
    }
}

/// 网页只接受 GET 和 HEAD，表单 POST 仅由已消费票据的服务插件入口接管。
pub(crate) async fn serve_cover(
    state: &AppState,
    user_id: i64,
    target: &CoverTarget,
    size: Option<u32>,
    method: &Method,
    headers: &HeaderMap,
    disposition: Option<HeaderValue>,
) -> Result<Response, CoverError> {
    if !matches!(*method, Method::GET | Method::HEAD) {
        return Ok((StatusCode::METHOD_NOT_ALLOWED, [(h::ALLOW, "GET, HEAD")]).into_response());
    }
    cover_response(state, user_id, target, size, method, headers, disposition).await
}

/// 两个入口都重新检查当前权限，再处理缓存和交付。
async fn cover_response(
    state: &AppState,
    user_id: i64,
    target: &CoverTarget,
    size: Option<u32>,
    method: &Method,
    headers: &HeaderMap,
    disposition: Option<HeaderValue>,
) -> Result<Response, CoverError> {
    let result = tokio::time::timeout(coverart::REQUEST_TIMEOUT, async {
        let source = coverart::resolve_target(state, user_id, target).await?;
        let mode = state.settings.snapshot().cover_mode;
        if mode == DeliveryMode::Redirect
            && let ResolvedCover::Remote(urls) = &source
            && urls.fallback.is_none()
            && let Some(primary) = &urls.primary
        {
            // 与图片抓取共用运行时私网策略，跳转也不能把被禁止的目标交给客户端。
            if let Ok(url) = reqwest::Url::parse(primary)
                && state.outbound.validate_url(&url).await.is_ok()
            {
                // 表单可能含客户端认证信息，明确要求后续请求改用 GET。
                let (status, cache) = if *method == Method::POST {
                    (StatusCode::SEE_OTHER, "private, no-store")
                } else {
                    (StatusCode::FOUND, "private, max-age=86400")
                };
                return Ok(Response::builder()
                    .status(status)
                    .header(h::LOCATION, url.as_str())
                    .header(h::CACHE_CONTROL, cache)
                    .header("referrer-policy", "no-referrer")
                    .body(Body::empty())
                    .expect("已校验的跳转地址有效"));
            }
            return Ok(image_response(
                state,
                coverart::placeholder(size),
                size,
                method,
                headers,
                disposition.clone(),
            ));
        }
        let mut image = state.covers.image(user_id, source, size).await;
        // 歌单能换回更早上传的图，图片日期无法表示绑定时间。仅用 ETag 校验。
        if matches!(target, CoverTarget::Playlist { .. }) {
            image.last_modified = None;
        }
        Ok(image_response(
            state,
            image,
            size,
            method,
            headers,
            disposition.clone(),
        ))
    })
    .await;
    // 超时与找不到图都返回占位图；权限/格式/数据库错误仍明确返回协议错误。
    result.unwrap_or_else(|_| {
        Ok(image_response(
            state,
            coverart::placeholder(size),
            size,
            method,
            headers,
            disposition,
        ))
    })
}

struct DeliveryBytes {
    data: Bytes,
    _permit: OwnedSemaphorePermit,
}
impl AsRef<[u8]> for DeliveryBytes {
    fn as_ref(&self) -> &[u8] {
        &self.data
    }
}

fn not_modified(image: &CoverImage, method: &Method, headers: &HeaderMap) -> bool {
    if image.origin == ImageOrigin::Placeholder {
        return false;
    }
    if headers.contains_key(h::IF_NONE_MATCH) {
        return image.etag.as_ref().is_some_and(|etag| {
            headers.get_all(h::IF_NONE_MATCH).iter().any(|value| {
                value.to_str().ok().is_some_and(|value| {
                    value.split(',').any(|candidate| {
                        let candidate = candidate.trim();
                        candidate == "*"
                            || candidate.strip_prefix("W/").unwrap_or(candidate) == etag
                    })
                })
            })
        });
    }
    // If-Modified-Since 只适用于 GET 与 HEAD。
    if *method == Method::POST {
        return false;
    }
    let Some(modified) = image.last_modified else {
        return false;
    };
    let requested = headers
        .get(h::IF_MODIFIED_SINCE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| httpdate::parse_http_date(value).ok());
    requested.is_some_and(|requested| {
        modified
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .zip(requested.duration_since(std::time::UNIX_EPOCH).ok())
            .is_some_and(|(modified, requested)| modified.as_secs() <= requested.as_secs())
    })
}

fn image_response(
    state: &AppState,
    mut image: CoverImage,
    size: Option<u32>,
    method: &Method,
    request_headers: &HeaderMap,
    disposition: Option<HeaderValue>,
) -> Response {
    let unchanged = not_modified(&image, method, request_headers);
    if unchanged && *method == Method::POST {
        return (
            StatusCode::PRECONDITION_FAILED,
            [(h::CACHE_CONTROL, "private, no-store")],
        )
            .into_response();
    }
    let permit =
        if !unchanged && *method != Method::HEAD && image.origin != ImageOrigin::Placeholder {
            match state.covers.acquire_delivery() {
                Ok(permit) => Some(permit),
                Err(_) => {
                    image = coverart::placeholder(size);
                    None
                }
            }
        } else {
            None
        };
    let mut response = Response::builder()
        .status(if unchanged {
            StatusCode::NOT_MODIFIED
        } else {
            StatusCode::OK
        })
        .header("x-content-type-options", "nosniff")
        .header("content-security-policy", "default-src 'none'; sandbox")
        .header("referrer-policy", "no-referrer");
    response = match image.origin {
        ImageOrigin::Placeholder => response
            .header(h::CACHE_CONTROL, "private, no-store, max-age=0")
            .header(h::PRAGMA, "no-cache")
            .header(h::EXPIRES, "0"),
        // 表单把认证信息和封面 ID 放在正文里，不同资源共用同一请求地址。
        _ if *method == Method::POST => response.header(h::CACHE_CONTROL, "private, no-store"),
        ImageOrigin::Stale => response.header(h::CACHE_CONTROL, "private, no-cache, max-age=0"),
        ImageOrigin::Uploaded => response.header(h::CACHE_CONTROL, "private, no-cache"),
        ImageOrigin::Board => response.header(h::CACHE_CONTROL, "private, max-age=86400"),
        ImageOrigin::Original | ImageOrigin::Custom => {
            response.header(h::CACHE_CONTROL, "private, max-age=900")
        }
    };
    if let Some(etag) = image.etag {
        response = response.header(h::ETAG, etag);
    }
    if let Some(modified) = image.last_modified {
        response = response.header(h::LAST_MODIFIED, httpdate::fmt_http_date(modified));
    }
    if let Some(disposition) = disposition {
        response = response.header(h::CONTENT_DISPOSITION, disposition);
    }
    if unchanged {
        return response.body(Body::empty()).expect("图片缓存头有效");
    }
    response = response
        .header(h::CONTENT_TYPE, image.content_type)
        .header(h::CONTENT_LENGTH, image.data.len());
    let body = if *method == Method::HEAD {
        Body::empty()
    } else if let Some(permit) = permit {
        // 额度随 Bytes 的最后一份网络缓冲一起释放，不能在正文刚被轮询时提前归还。
        Body::from(Bytes::from_owner(DeliveryBytes {
            data: image.data,
            _permit: permit,
        }))
    } else {
        Body::from(image.data)
    };
    response.body(body).expect("图片响应头有效")
}
