use std::{rc::Rc, time::Duration};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use lxsc_plugin_sdk::{OutboundError, OutboundRequestOptions};
use reqwest::{
    Method, Request, Url,
    header::{self, HeaderMap, HeaderName, HeaderValue},
};
use rquickjs::{Coerced, Ctx, Function, Null, Object, Persistent, Value};

use crate::{
    CancellationToken, HttpClient,
    codec::{buffer, bytes},
    worker::{FetchTask, State},
};

const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

pub(crate) struct Start {
    pub id: u32,
    options: Options,
    cancelled: CancellationToken,
    owner_cancelled: CancellationToken,
    lifetime: CancellationToken,
    body_limit: usize,
}

struct Options {
    url: String,
    method: String,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
    timeout: Duration,
    follow: usize,
    insecure: bool,
}

pub(crate) struct Response {
    // 保留详细响应里的 SDK 额度，直到 JS 消费或丢弃回调，避免正文在完成通道中无限积压。
    details: lxsc_plugin_sdk::OutboundDetails,
    headers: HeaderMap,
    body: Vec<u8>,
}

pub(crate) struct Failure {
    code: &'static str,
    message: String,
}

impl From<OutboundError> for Failure {
    fn from(error: OutboundError) -> Self {
        let code = match &error {
            OutboundError::Timeout => "ETIMEDOUT",
            OutboundError::BodyTooLarge(_) => "ERESPONSETOOLARGE",
            OutboundError::Dns(_) | OutboundError::NoAddress => "ENOTFOUND",
            OutboundError::Transport(e) if e.kind() == std::io::ErrorKind::TimedOut => "ETIMEDOUT",
            _ => "ECONNRESET",
        };
        Self {
            code,
            message: error.to_string(),
        }
    }
}

impl Failure {
    fn invalid(message: &str) -> Self {
        Self {
            code: "ECONNRESET",
            message: message.into(),
        }
    }
    fn cancelled() -> Self {
        Self {
            code: "ECANCELED",
            message: "HTTP 请求已取消".into(),
        }
    }
}

pub(crate) fn install<'js>(
    ctx: &Ctx<'js>,
    host: &Object<'js>,
    state: Rc<State>,
    http: HttpClient,
) -> rquickjs::Result<()> {
    host.set(
        "fetch",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, opts: Object<'js>, callback: Function<'js>| {
                let owner = state.owner(&ctx)?;
                let options = Options::from_js(&ctx, &opts, &state)?;
                let cancelled = CancellationToken::new();
                let handle = Object::new(ctx.clone())?;
                let abort = cancelled.clone();
                handle.set("abort", Function::new(ctx.clone(), move || abort.cancel())?)?;
                let id = match state.reserve(&ctx) {
                    Ok(id) => id,
                    Err(_) => {
                        let _ = ctx.catch();
                        deliver(
                            &ctx,
                            callback,
                            Err(Failure {
                                code: "EBUSY",
                                message: "JS HTTP 资源额度已满".into(),
                            }),
                        )?;
                        return Ok(handle);
                    }
                };
                let start = Start {
                    id,
                    options,
                    cancelled: cancelled.clone(),
                    owner_cancelled: owner.cancelled.clone(),
                    lifetime: state.lifetime.clone(),
                    body_limit: state.options.max_body_bytes,
                };
                state.fetches.borrow_mut().insert(
                    id,
                    FetchTask {
                        owner,
                        cancelled,
                        callback: Persistent::save(&ctx, callback),
                    },
                );
                let complete = state.completed.clone();
                let http = http.clone();
                // 只把 Rust 请求数据放到网络运行时，绝不把 callback/JS Value 移出专属线程。
                let task = state.network.spawn(async move {
                    let result = execute(http, start).await;
                    let _ = complete.send(result);
                });
                state.network_tasks.borrow_mut().insert(id, task);
                Ok::<_, rquickjs::Error>(handle)
            },
        )?,
    )
}

impl Options {
    fn from_js<'js>(ctx: &Ctx<'js>, opts: &Object<'js>, state: &State) -> rquickjs::Result<Self> {
        let mut headers = Vec::new();
        if let Some(values) = opts.get::<_, Option<Object>>("headers")? {
            for entry in values.props::<String, Option<Coerced<String>>>() {
                let (key, value) = entry?;
                if let Some(value) = value {
                    headers.push((key, value.0));
                }
            }
        }
        let body = match opts.get::<_, Option<Value>>("body")? {
            Some(value) if value.is_string() => {
                Some(value.get::<Coerced<String>>()?.0.into_bytes())
            }
            Some(value) => Some(bytes(ctx, value, state)?),
            None => None,
        };
        let timeout = opts
            .get::<_, Option<Coerced<i64>>>("timeout")?
            .map_or(0, |v| v.0);
        Ok(Self {
            url: opts
                .get::<_, Option<Coerced<String>>>("url")?
                .map_or_else(String::new, |v| v.0),
            method: opts
                .get::<_, Option<Coerced<String>>>("method")?
                .map(|v| v.0)
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "GET".into()),
            headers,
            body,
            timeout: Duration::from_millis(if (1..=60_000).contains(&timeout) {
                timeout as u64
            } else {
                60_000
            }),
            follow: opts
                .get::<_, Option<Coerced<i64>>>("follow")?
                .map_or(0, |v| v.0.max(0) as usize),
            insecure: opts
                .get::<_, Option<Coerced<bool>>>("insecure")?
                .is_some_and(|v| v.0),
        })
    }
}

pub(crate) async fn execute(http: HttpClient, start: Start) -> (u32, Result<Response, Failure>) {
    let result = tokio::select! {
        biased;
        () = start.cancelled.cancelled() => Err(Failure::cancelled()),
        () = start.owner_cancelled.cancelled() => Err(Failure::cancelled()),
        () = start.lifetime.cancelled() => Err(Failure::cancelled()),
        result = request(http, start.options, start.body_limit) => result,
    };
    (start.id, result)
}

async fn request(http: HttpClient, opts: Options, body_limit: usize) -> Result<Response, Failure> {
    let mut url = Url::parse(&opts.url).map_err(|_| Failure::invalid("请求 URL 无效"))?;
    let method = Method::from_bytes(opts.method.as_bytes())
        .map_err(|_| Failure::invalid("HTTP 方法无效"))?;
    let mut headers = HeaderMap::new();
    for (name, value) in opts.headers {
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| Failure::invalid("HTTP 请求头名称无效"))?;
        let value =
            HeaderValue::from_str(&value).map_err(|_| Failure::invalid("HTTP 请求头值无效"))?;
        headers.insert(name, value);
    }
    if !url.username().is_empty() || url.password().is_some() {
        let user = percent_encoding::percent_decode_str(url.username()).collect::<Vec<_>>();
        let password = percent_encoding::percent_decode_str(url.password().unwrap_or_default())
            .collect::<Vec<_>>();
        let mut auth = user;
        auth.push(b':');
        auth.extend(password);
        if !headers.contains_key(header::AUTHORIZATION) {
            let mut value =
                HeaderValue::from_str(&format!("Basic {}", STANDARD.encode(auth))).unwrap();
            value.set_sensitive(true);
            headers.insert(header::AUTHORIZATION, value);
        }
        url.set_username("")
            .map_err(|_| Failure::invalid("URL 凭据无效"))?;
        url.set_password(None)
            .map_err(|_| Failure::invalid("URL 凭据无效"))?;
    }
    if headers.get(header::USER_AGENT).is_none_or(|v| v.is_empty()) {
        headers.insert(header::USER_AGENT, HeaderValue::from_static(USER_AGENT));
    }
    // 对齐 net/http.Transport：显式 Accept-Encoding、Range 与 HEAD 不启用透明解压。
    let gzip = headers
        .get(header::ACCEPT_ENCODING)
        .is_none_or(|v| v.is_empty())
        && headers.get(header::RANGE).is_none_or(|v| v.is_empty())
        && method != Method::HEAD;
    if gzip {
        headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
    }
    let mut request = Request::new(method, url);
    *request.headers_mut() = headers;
    *request.body_mut() = opts.body.map(reqwest::Body::from);
    *request.timeout_mut() = Some(opts.timeout);
    let options = OutboundRequestOptions {
        insecure: opts.insecure,
        max_redirects: opts.follow,
        return_last_redirect: true,
        use_request_host: true,
    };
    let mut details = match http {
        HttpClient::Plugin(client) => client.execute_detailed(request, options).await,
        HttpClient::Standalone(client) => client.execute_detailed(request, options).await,
    }
    .map_err(Failure::from)?;
    let limit = details.max_body_bytes.min(body_limit);
    let mut headers = std::mem::take(&mut details.response.headers);
    let mut body = details.response.body.to_vec();
    details.response.body = Default::default();
    if gzip
        && headers
            .get(header::CONTENT_ENCODING)
            .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"gzip"))
    {
        body = crate::codec::zlib("gunzip", &body, limit).map_err(|e| Failure {
            code: if e.to_string().contains("超过大小限制") {
                "ERESPONSETOOLARGE"
            } else {
                "ECONNRESET"
            },
            message: e.to_string(),
        })?;
        headers.remove(header::CONTENT_ENCODING);
        headers.remove(header::CONTENT_LENGTH);
    }
    if body.len() > limit {
        return Err(Failure {
            code: "ERESPONSETOOLARGE",
            message: "HTTP 响应超过大小限制".into(),
        });
    }
    Ok(Response {
        details,
        headers,
        body,
    })
}

pub(crate) fn deliver<'js>(
    ctx: &Ctx<'js>,
    callback: Function<'js>,
    result: Result<Response, Failure>,
) -> rquickjs::Result<()> {
    match result {
        Ok(response) => {
            let value = Object::new(ctx.clone())?;
            value.set("statusCode", response.details.response.status.as_u16())?;
            value.set("statusMessage", response.details.status_message)?;
            let headers = Object::new(ctx.clone())?;
            for name in response.headers.keys() {
                let values = response
                    .headers
                    .get_all(name)
                    .iter()
                    .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
                    .collect::<Vec<_>>();
                if *name == header::SET_COOKIE {
                    headers.set(name.as_str(), values)?;
                } else {
                    headers.set(name.as_str(), values.join(", "))?;
                }
            }
            value.set("headers", headers)?;
            value.set("raw", buffer(ctx, response.body)?)?;
            callback.call((Null, value))
        }
        Err(error) => {
            let value = Object::new(ctx.clone())?;
            value.set("code", error.code)?;
            value.set("message", error.message)?;
            callback.call((value, Null))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 出站错误映射不需要真实dns或公网() {
        assert_eq!(
            Failure::from(OutboundError::Dns(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "离线 DNS 错误"
            )))
            .code,
            "ENOTFOUND"
        );
        assert_eq!(Failure::from(OutboundError::NoAddress).code, "ENOTFOUND");
        assert_eq!(Failure::from(OutboundError::Timeout).code, "ETIMEDOUT");
        assert_eq!(
            Failure::from(OutboundError::Transport(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "超时"
            )))
            .code,
            "ETIMEDOUT"
        );
        assert_eq!(
            Failure::from(OutboundError::BodyTooLarge(1)).code,
            "ERESPONSETOOLARGE"
        );
        assert_eq!(
            Failure::from(OutboundError::PrivateAddress).code,
            "ECONNRESET"
        );
    }
}
