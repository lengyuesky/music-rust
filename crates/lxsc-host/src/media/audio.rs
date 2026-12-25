//! 音频票据交付：跳转、HEAD 与有界内存的流式代理；读失败绝不伪装成正常 EOF。

use std::{
    future::Future,
    io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use axum::{
    body::Body,
    response::{IntoResponse, Response},
};
use http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use http_body::{Body as HttpBody, Frame, SizeHint};
use lxsc_outbound::{Bytes, ResponseBody};
use lxsc_proto::{ErrorCode, host::MediaDelivery};
use tokio::{task::JoinHandle, time::Instant};

use super::{
    DeliveryRequest,
    range::{ContentRange, header_text},
};
use crate::{
    AppState,
    playback::{AdmissionPermit, AudioTicket, Playback, PlaybackError, Selected},
    router::ClientRequest,
};

pub(crate) async fn deliver_audio(state: &AppState, request: DeliveryRequest) -> Response {
    let plugin = request.client_request.plugin_id.as_str();
    let Some(ticket) = state
        .playback
        .consume_ticket(&request.ticket, Some(plugin), None)
    else {
        return invalid_ticket();
    };
    deliver_ticket(state, ticket, &request.client_request, request.disposition).await
}

pub(crate) async fn deliver_web_audio(
    state: &AppState,
    ticket: &str,
    user: i64,
    context: &ClientRequest,
    disposition: Option<HeaderValue>,
) -> Response {
    let Some(ticket) = state.playback.consume_ticket(ticket, None, Some(user)) else {
        return invalid_ticket();
    };
    deliver_ticket(state, ticket, context, disposition).await
}

fn invalid_ticket() -> Response {
    (
        StatusCode::BAD_GATEWAY,
        [(header::CACHE_CONTROL, "no-store")],
        "音频票据无效、已过期或归属不符",
    )
        .into_response()
}

async fn deliver_ticket(
    state: &AppState,
    mut ticket: AudioTicket,
    context: &ClientRequest,
    disposition: Option<HeaderValue>,
) -> Response {
    if ticket.method != context.method
        || ticket.original_range.as_ref() != context.headers.get(header::RANGE)
        || ticket.original_if_range.as_ref() != context.headers.get(header::IF_RANGE)
    {
        state
            .playback
            .finish_delivery(
                ticket.log.take(),
                &ticket.selected,
                "failed",
                StatusCode::BAD_GATEWAY,
                "ticket",
                Some("request_mismatch"),
                std::time::Duration::ZERO,
            )
            .await;
        return invalid_ticket();
    }
    // 票据不是绕过删除用户的授权；交付时再检查一遍当前用户。
    let user_error = match state.db.user(ticket.user_id).await {
        Ok(Some(_)) => None,
        Ok(None) => Some(PlaybackError::new(ErrorCode::NotFound, "用户不存在")),
        Err(error) => {
            tracing::error!(%error,"音频交付用户查询失败");
            Some(PlaybackError::new(ErrorCode::Internal, "音频交付失败"))
        }
    };
    if let Some(error) = user_error {
        state
            .playback
            .finish_delivery(
                ticket.log.take(),
                &ticket.selected,
                "failed",
                error.status(),
                "user",
                Some(error.0.code.as_str()),
                std::time::Duration::ZERO,
            )
            .await;
        return error.into_response();
    }
    let selected = &ticket.selected;
    if ticket.delivery == MediaDelivery::Redirect {
        let mut response = Response::builder()
            .status(StatusCode::FOUND)
            .header(header::LOCATION, &selected.url)
            .header(header::CACHE_CONTROL, "no-store")
            .header("referrer-policy", "no-referrer");
        if let Some(disposition) = disposition {
            response = response.header(header::CONTENT_DISPOSITION, disposition);
        }
        state
            .playback
            .finish_delivery(
                ticket.log.take(),
                selected,
                "success",
                StatusCode::FOUND,
                "redirect",
                None,
                std::time::Duration::ZERO,
            )
            .await;
        return response
            .body(Body::empty())
            .unwrap_or_else(|_| PlaybackError::unavailable("exhausted").into_response());
    }
    let upstream = match ticket.response.take() {
        Some(response) => response,
        None => match state
            .playback
            .open_proxy(selected, context, ticket.if_range.as_ref(), ticket.purpose)
            .await
        {
            Ok(response) => response,
            Err(error) => {
                if error.0.code != ErrorCode::RangeNotSatisfiable {
                    state
                        .playback
                        .report_failure(selected, "proxy_response")
                        .await;
                }
                state
                    .playback
                    .finish_delivery(
                        ticket.log.take(),
                        selected,
                        "failed",
                        error.status(),
                        "proxy_response",
                        Some(error.0.code.as_str()),
                        std::time::Duration::ZERO,
                    )
                    .await;
                return error.into_response();
            }
        },
    };
    let status = upstream.status;
    let mut headers = media_headers(&upstream.headers, disposition);
    if !headers.contains_key(header::ACCEPT_RANGES)
        && let Some(value) = selected
            .media
            .accept_ranges
            .as_ref()
            .and_then(|value| HeaderValue::from_str(value).ok())
    {
        headers.insert(header::ACCEPT_RANGES, value);
    }
    if context.method == Method::HEAD || status == StatusCode::RANGE_NOT_SATISFIABLE {
        drop(upstream.body);
        let outcome = if status == StatusCode::RANGE_NOT_SATISFIABLE {
            "failed"
        } else {
            "success"
        };
        state
            .playback
            .finish_delivery(
                ticket.log.take(),
                selected,
                outcome,
                status,
                if status == StatusCode::RANGE_NOT_SATISFIABLE {
                    "range"
                } else {
                    "head"
                },
                (status == StatusCode::RANGE_NOT_SATISFIABLE).then_some("range_not_satisfiable"),
                std::time::Duration::ZERO,
            )
            .await;
        let mut response = Response::new(Body::empty());
        *response.status_mut() = status;
        *response.headers_mut() = headers;
        return response;
    }
    let expected = header_text(&headers, header::CONTENT_LENGTH.as_str())
        .and_then(|v| v.parse().ok())
        .or_else(|| {
            header_text(&headers, header::CONTENT_RANGE.as_str())
                .and_then(ContentRange::parse)
                .map(|r| r.end - r.start + 1)
        });
    let body = AudioBody {
        inner: Some(upstream.body),
        service: state.playback.clone(),
        selected: ticket.selected,
        log: ticket.log,
        request_started: ticket.request_started,
        first_frame_log: None,
        permit: ticket.permit.map(Arc::new),
        expected,
        received: 0,
        status,
        finished: false,
        stop: Box::pin(state.playback.transmission_stop().cancelled_owned()),
        started: Instant::now(),
    };
    let mut response = Response::new(Body::new(body));
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
}

fn media_headers(upstream: &HeaderMap, disposition: Option<HeaderValue>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for name in [
        header::CONTENT_TYPE,
        header::CONTENT_LENGTH,
        header::CONTENT_RANGE,
        header::ACCEPT_RANGES,
        header::ETAG,
        header::LAST_MODIFIED,
    ] {
        if let Some(value) = upstream.get(&name) {
            headers.insert(name, value.clone());
        }
    }
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    if let Some(disposition) = disposition {
        headers.insert(header::CONTENT_DISPOSITION, disposition);
    }
    headers
}

struct DeliveryChunk {
    data: Bytes,
    _permit: Option<Arc<AdmissionPermit>>,
}
impl AsRef<[u8]> for DeliveryChunk {
    fn as_ref(&self) -> &[u8] {
        &self.data
    }
}
struct AudioBody {
    inner: Option<ResponseBody>,
    service: Playback,
    selected: Selected,
    log: Option<crate::db::PlaybackLog>,
    request_started: Instant,
    first_frame_log: Option<JoinHandle<()>>,
    permit: Option<Arc<AdmissionPermit>>,
    expected: Option<u64>,
    received: u64,
    status: StatusCode,
    finished: bool,
    stop: Pin<Box<dyn Future<Output = ()> + Send>>,
    started: Instant,
}
impl AudioBody {
    fn finish(
        &mut self,
        outcome: &'static str,
        error: Option<&'static str>,
        upstream_failed: bool,
    ) {
        if self.finished {
            return;
        }
        self.finished = true;
        self.inner.take();
        self.permit.take();
        self.service.spawn_feedback(
            self.selected.clone(),
            self.log.take(),
            self.first_frame_log.take(),
            outcome,
            self.status,
            error,
            upstream_failed,
            self.started.elapsed(),
        );
    }
}
impl HttpBody for AudioBody {
    type Data = Bytes;
    type Error = io::Error;
    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        let this = self.get_mut();
        if this.finished {
            return Poll::Ready(None);
        }
        if this.stop.as_mut().poll(cx).is_ready() {
            this.finish("interrupted", Some("shutdown"), false);
            return Poll::Ready(Some(Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "宿主停止音频传输",
            ))));
        }
        loop {
            let Some(inner) = this.inner.as_mut() else {
                return Poll::Ready(None);
            };
            match Pin::new(inner).poll_frame(cx) {
                Poll::Ready(Some(Ok(frame))) => match frame.into_data() {
                    Ok(data) => {
                        this.received = this.received.saturating_add(data.len() as u64);
                        if this
                            .expected
                            .is_some_and(|expected| this.received > expected)
                        {
                            this.finish("interrupted", Some("length_mismatch"), true);
                            return Poll::Ready(Some(Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "上游音频超过声明长度",
                            ))));
                        }
                        let end = this.inner.as_ref().is_some_and(HttpBody::is_end_stream);
                        if end
                            && this
                                .expected
                                .is_some_and(|expected| expected != this.received)
                        {
                            this.finish("interrupted", Some("early_eof"), true);
                            return Poll::Ready(Some(Err(io::Error::new(
                                io::ErrorKind::UnexpectedEof,
                                "上游音频提前结束",
                            ))));
                        }
                        if this.first_frame_log.is_none()
                            && !data.is_empty()
                            && let Some(log) = &this.log
                        {
                            this.first_frame_log = Some(this.service.spawn_first_frame_log(
                                log.id,
                                &this.selected,
                                this.status,
                                this.request_started.elapsed(),
                            ));
                        }
                        let data = Bytes::from_owner(DeliveryChunk {
                            data,
                            _permit: this.permit.clone(),
                        });
                        if end {
                            this.finish("success", None, false);
                        }
                        return Poll::Ready(Some(Ok(Frame::data(data))));
                    }
                    Err(_) => continue, // 不向客户端透传上游 trailers（其中可能有敏感头）。
                },
                Poll::Ready(Some(Err(_))) => {
                    this.finish("interrupted", Some("upstream_read"), true);
                    return Poll::Ready(Some(Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "上游音频传输失败",
                    ))));
                }
                Poll::Ready(None) => {
                    if this
                        .expected
                        .is_some_and(|expected| expected != this.received)
                    {
                        this.finish("interrupted", Some("early_eof"), true);
                        return Poll::Ready(Some(Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "上游音频提前结束",
                        ))));
                    }
                    this.finish("success", None, false);
                    return Poll::Ready(None);
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
    fn is_end_stream(&self) -> bool {
        self.finished
    }
    fn size_hint(&self) -> SizeHint {
        let mut hint = SizeHint::new();
        if let Some(expected) = self.expected {
            hint.set_exact(expected.saturating_sub(self.received));
        }
        hint
    }
}
impl Drop for AudioBody {
    fn drop(&mut self) {
        self.finish("interrupted", Some("client_cancelled"), false);
    }
}
