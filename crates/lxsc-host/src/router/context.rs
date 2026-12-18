//! 构造可信请求上下文并清理、重写 HTTP 头。

use super::*;

use super::forward::ClientAddr;

pub(crate) fn matches_prefix(path: &str, prefix: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// host.sock 只接受经 TCP 入口生成、归属当前调用插件且仍在处理的请求标识。
#[derive(Clone, Default)]
pub(crate) struct RequestRegistry {
    pub(super) live: Arc<Mutex<HashMap<String, Arc<ClientRequest>>>>,
}

// 入口上下文供后续播放交付和认证限频使用；本阶段只接入验证与交付桩。
#[allow(
    dead_code,
    reason = "原客户端上下文为 H1 认证限频及 H3/H4 媒体交付预留"
)]
pub(crate) struct ClientRequest {
    pub(crate) id: String,
    pub(crate) plugin_id: String,
    pub(crate) method: Method,
    pub(crate) headers: HeaderMap,
    pub(crate) client_ip: IpAddr,
    pub(crate) secure: bool,
}

pub(crate) struct ActiveRequest {
    pub(crate) context: Arc<ClientRequest>,
    registry: RequestRegistry,
}

impl RequestRegistry {
    pub(crate) fn register(
        &self,
        plugin_id: &str,
        method: Method,
        headers: HeaderMap,
        client_ip: IpAddr,
        secure: bool,
    ) -> ActiveRequest {
        loop {
            let id = random_token(16);
            let mut live = self.live.lock().expect("请求登记表不可用");
            if let Entry::Vacant(slot) = live.entry(id.clone()) {
                let context = Arc::new(ClientRequest {
                    id,
                    plugin_id: plugin_id.into(),
                    method,
                    headers,
                    client_ip,
                    secure,
                });
                slot.insert(context.clone());
                return ActiveRequest {
                    context,
                    registry: self.clone(),
                };
            }
        }
    }

    pub(crate) fn get(&self, plugin_id: &str, id: &str) -> Option<Arc<ClientRequest>> {
        self.live
            .lock()
            .expect("请求登记表不可用")
            .get(id)
            .filter(|request| request.plugin_id == plugin_id)
            .cloned()
    }
}

impl Drop for ActiveRequest {
    fn drop(&mut self) {
        self.registry
            .live
            .lock()
            .expect("请求登记表不可用")
            .remove(&self.context.id);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DeliveryKind {
    Audio,
    Cover,
}
pub(super) fn plugin_uri(original: &Uri, mount: &str) -> Result<Uri, http::Error> {
    let relative = original
        .path()
        .strip_prefix(mount)
        .expect("入口路由匹配挂载路径");
    let relative = if relative.is_empty() { "/" } else { relative };
    // /v1 属控制面；字面 /_c 也转义，SDK 只剥掉一层 /_c，避免路径别名。
    let mut target = if matches_prefix(relative, "/v1") || matches_prefix(relative, "/_c") {
        format!("/_c{relative}")
    } else {
        relative.to_owned()
    };
    if let Some(query) = original.query() {
        target.push('?');
        target.push_str(query);
    }
    Uri::builder().path_and_query(target).build()
}

/// 对端必须显式可信，且代理应覆盖 X-Forwarded-Proto 并追加或重写 X-Forwarded-For。
pub(super) fn client_address(
    peer: IpAddr,
    headers: &HeaderMap,
    trusted: &[IpNet],
) -> (IpAddr, bool) {
    let peer = peer.to_canonical();
    let is_trusted = |ip: IpAddr| trusted.iter().any(|net| net.contains(&ip));
    if !is_trusted(peer) {
        return (peer, false);
    }
    let secure = single_header(headers, "x-forwarded-proto")
        .ok()
        .flatten()
        .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"https"));
    let mut chain = Vec::new();
    for value in headers.get_all("x-forwarded-for").iter() {
        for item in value.as_bytes().split(|&byte| byte == b',') {
            if chain.len() == 32 {
                return (peer, secure);
            }
            chain.push(item);
        }
    }
    let mut client = peer;
    for item in chain.into_iter().rev() {
        if !is_trusted(client) {
            break;
        }
        let Some(ip) = str::from_utf8(item.trim_ascii())
            .ok()
            .and_then(|value| value.parse::<IpAddr>().ok())
        else {
            return (peer, secure);
        };
        client = ip.to_canonical();
    }
    (client, secure)
}

pub(crate) fn request_client(
    parts: &http::request::Parts,
    config: &crate::config::Config,
) -> Option<(IpAddr, bool)> {
    let ConnectInfo(ClientAddr(peer)) = parts.extensions.get::<ConnectInfo<ClientAddr>>()?;
    let trusted = if config.trust_proxy {
        config.trusted_proxies.as_slice()
    } else {
        &[]
    };
    Some(client_address(peer.ip(), &parts.headers, trusted))
}

/// Web 与服务转发共用 Host 校验和 HTTPS 来源，不采信 X-Forwarded-Host。
pub(crate) fn request_origin(headers: &HeaderMap, uri: &Uri, secure: bool) -> Option<String> {
    let host = origin_host(headers, uri)?;
    Some(format!(
        "{}://{}",
        if secure { "https" } else { "http" },
        host.to_str().ok()?
    ))
}

pub(crate) fn single_header<'a>(
    headers: &'a HeaderMap,
    name: &str,
) -> Result<Option<&'a HeaderValue>, ()> {
    let all = headers.get_all(name);
    let mut values = all.iter();
    let first = values.next();
    if values.next().is_some() {
        Err(())
    } else {
        Ok(first)
    }
}

pub(super) fn origin_host(headers: &HeaderMap, uri: &Uri) -> Option<HeaderValue> {
    let raw_host = single_header(headers, h::HOST.as_str()).ok()?;
    let authority = match raw_host {
        Some(host) => host.to_str().ok()?.parse::<Authority>().ok()?,
        None => uri.authority()?.clone(),
    };
    let raw = authority.as_str();
    if raw.contains('@')
        || authority.host().is_empty()
        || (raw != authority.host() && authority.port().is_none())
        || uri.authority().is_some_and(|target| target != &authority)
    {
        return None;
    }
    raw_host
        .cloned()
        .or_else(|| HeaderValue::from_str(raw).ok())
}

pub(super) fn remove_hop_by_hop(headers: &mut HeaderMap) {
    let connection_options: Vec<_> = headers
        .get_all(h::CONNECTION)
        .iter()
        .flat_map(|value| value.as_bytes().split(|&byte| byte == b','))
        .filter_map(|name| HeaderName::from_bytes(name.trim_ascii()).ok())
        .collect();
    for name in connection_options {
        headers.remove(name);
    }
    for name in [
        "connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "proxy-connection",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ] {
        headers.remove(name);
    }
}

pub(super) fn remove_private_headers(headers: &mut HeaderMap, from_client: bool) {
    let remove: Vec<_> = headers
        .keys()
        .filter(|name| {
            let name = name.as_str();
            name.starts_with(p::LXSC_PREFIX)
                || (from_client
                    && (name.starts_with("x-forwarded-")
                        || matches!(name, "forwarded" | "x-real-ip")))
        })
        .cloned()
        .collect();
    for name in remove {
        headers.remove(name);
    }
}

pub(super) struct Directive {
    pub(super) kind: DeliveryKind,
    pub(super) ticket: String,
    pub(super) disposition: Option<HeaderValue>,
}

pub(super) fn delivery_directive(
    status: StatusCode,
    headers: &HeaderMap,
) -> Result<Option<Directive>, ()> {
    let kind_and_ticket = match (
        single_header(headers, p::DELIVER)?,
        single_header(headers, p::DELIVER_COVER)?,
    ) {
        (None, None) => return Ok(None),
        (Some(ticket), None) => (DeliveryKind::Audio, ticket),
        (None, Some(ticket)) => (DeliveryKind::Cover, ticket),
        (Some(_), Some(_)) => return Err(()),
    };
    if status != StatusCode::OK {
        return Err(());
    }
    let (kind, ticket) = kind_and_ticket;
    let ticket = ticket.to_str().map_err(|_| ())?;
    if ticket.is_empty() || ticket.bytes().any(|byte| byte.is_ascii_whitespace()) {
        return Err(());
    }
    Ok(Some(Directive {
        kind,
        ticket: ticket.to_owned(),
        disposition: single_header(headers, p::DELIVER_DISPOSITION)?.cloned(),
    }))
}
