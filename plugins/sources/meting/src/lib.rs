mod hmac_sha1;
use async_trait::async_trait;
use lxsc_plugin_sdk::{
    LogLevel, OutboundError, OutboundRequestOptions, OutboundResponse, PluginContext, PluginResult,
    SourcePlugin,
};
use lxsc_proto::{
    ErrorCode, Lyrics, PicResponse, PluginError, Quality, TrackMediaRequest,
    source::{
        InstanceCapability, InstanceMeta, LoadInstanceRequest, LoadInstanceResponse,
        MusicUrlRequest, MusicUrlResponse, SourceAction, reason,
    },
    validate_track_key,
};
use reqwest::{Method, Request, StatusCode, Url, header};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

const MAX_BODY: usize = 1 << 20;
#[derive(Default)]
pub struct MetingPlugin {
    instances: Mutex<HashMap<String, Arc<Instance>>>,
}
struct Instance {
    base: Url,
    platforms: HashSet<String>,
    max: Quality,
    send_br: bool,
    token: String,
    auth_param: String,
    lyric: bool,
    pic: bool,
    insecure: bool,
    paused_until: Mutex<Option<Pause>>,
}
struct Pause {
    until: Instant,
    code: ErrorCode,
    reason: Option<&'static str>,
    message: &'static str,
}
fn err(code: ErrorCode, msg: &str) -> PluginError {
    PluginError::new(code, msg)
}
fn value<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}
fn boolean(v: &Value, k: &str, d: bool) -> PluginResult<bool> {
    match v.get(k) {
        None | Some(Value::Null) => Ok(d),
        Some(x) => x
            .as_bool()
            .ok_or_else(|| err(ErrorCode::LoadFailed, "字段类型无效")),
    }
}
fn quality(s: &str) -> Option<Quality> {
    Some(match s {
        "128k" => Quality::K128,
        "192k" => Quality::K192,
        "320k" => Quality::K320,
        "flac" => Quality::Flac,
        "flac24bit" => Quality::Flac24bit,
        _ => return None,
    })
}
fn get_string(v: &Value, k: &str, d: &str) -> PluginResult<String> {
    match v.get(k) {
        None | Some(Value::Null) => Ok(d.into()),
        Some(x) => x
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| err(ErrorCode::LoadFailed, "字段类型无效")),
    }
}
fn platform(s: &str) -> Option<&'static str> {
    match s {
        "wy" | "netease" => Some("wy"),
        "tx" | "tencent" => Some("tx"),
        "kg" | "kugou" => Some("kg"),
        "kw" | "kuwo" => Some("kw"),
        _ => None,
    }
}
fn api_platform(s: &str) -> &'static str {
    match s {
        "wy" => "netease",
        "tx" => "tencent",
        "kg" => "kugou",
        _ => "kuwo",
    }
}
impl Instance {
    fn url(&self, platform: &str, kind: &str, id: &str, br: Option<&str>) -> Url {
        let mut u = self.base.clone();
        let mut pairs: Vec<(String, String)> = u
            .query_pairs()
            .filter(|(key, _)| {
                !["server", "type", "id", "br", "auth", "token"].contains(&key.as_ref())
            })
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        pairs.extend([
            ("server".into(), api_platform(platform).into()),
            ("type".into(), kind.into()),
            ("id".into(), id.into()),
        ]);
        if let Some(br) = br {
            pairs.push(("br".into(), br.into()));
        }
        if !self.token.is_empty() {
            pairs.push((
                self.auth_param.clone(),
                hmac_sha1::hmac_sha1_hex(
                    self.token.as_bytes(),
                    format!("{}{}{}", api_platform(platform), kind, id).as_bytes(),
                ),
            ));
        }
        u.set_query(None);
        u.query_pairs_mut().extend_pairs(pairs);
        u
    }
}
impl MetingPlugin {
    pub fn load_instance(
        &self,
        handle: &str,
        req: LoadInstanceRequest,
    ) -> PluginResult<LoadInstanceResponse> {
        if req.payload_b64.is_some() {
            return Err(err(ErrorCode::LoadFailed, "Meting 不接受实例主体"));
        }
        let fields = Value::Object(req.fields.into_iter().collect());
        let raw = match fields.get("baseUrl") {
            Some(Value::String(value)) => value.trim(),
            _ => return Err(err(ErrorCode::LoadFailed, "baseUrl 无效")),
        };
        let base = Url::parse(raw).map_err(|_| err(ErrorCode::LoadFailed, "baseUrl 无效"))?;
        if !matches!(base.scheme(), "http" | "https")
            || base.host_str().is_none()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.fragment().is_some()
        {
            return Err(err(
                ErrorCode::LoadFailed,
                "baseUrl 必须为无凭据和片段的 HTTP(S) 地址",
            ));
        }
        let mut platforms = HashSet::new();
        for name in get_string(&fields, "platforms", "wy,tx")?
            .split(|c: char| c == ',' || c.is_whitespace())
            .map(str::trim)
            .filter(|x| !x.is_empty())
        {
            platforms.insert(
                platform(&name.to_ascii_lowercase())
                    .ok_or_else(|| err(ErrorCode::LoadFailed, "未知平台"))?
                    .to_owned(),
            );
        }
        if platforms.is_empty() {
            return Err(err(ErrorCode::LoadFailed, "至少启用一个平台"));
        }
        let max = quality(&get_string(&fields, "maxQuality", "320k")?)
            .ok_or_else(|| err(ErrorCode::LoadFailed, "maxQuality 无效"))?;
        let auth_param = get_string(&fields, "authParam", "auth")?;
        let auth_param = auth_param.trim().to_owned();
        if !matches!(auth_param.as_str(), "auth" | "token") {
            return Err(err(ErrorCode::LoadFailed, "authParam 无效"));
        }
        let token = get_string(&fields, "authToken", "")?;
        let token = token.trim().to_owned();
        let send_br = boolean(&fields, "sendBr", false)?;
        let lyric = boolean(&fields, "enableLyric", false)?;
        let pic = boolean(&fields, "enablePic", false)?;
        let insecure = boolean(&fields, "insecure", false)?;
        let instance = Arc::new(Instance {
            base: base.clone(),
            platforms: platforms.clone(),
            max,
            send_br,
            token,
            auth_param,
            lyric,
            pic,
            insecure,
            paused_until: Mutex::new(None),
        });
        let mut capabilities = Vec::new();
        for p in ["wy", "tx", "kg", "kw"] {
            if platforms.contains(p) {
                let mut actions = vec![SourceAction::MusicUrl];
                if instance.lyric {
                    actions.push(SourceAction::Lyric);
                }
                if instance.pic {
                    actions.push(SourceAction::Pic);
                }
                capabilities.push(InstanceCapability {
                    platform: p.into(),
                    actions,
                    qualities: [
                        Quality::K128,
                        Quality::K192,
                        Quality::K320,
                        Quality::Flac,
                        Quality::Flac24bit,
                    ]
                    .into_iter()
                    .filter(|q| q.rank() <= max.rank())
                    .collect(),
                });
            }
        }
        let mut instances = self.instances.lock().unwrap();
        if let Some(previous) = instances.get(handle)
            && previous.base == instance.base
            && previous.token == instance.token
            && previous.auth_param == instance.auth_param
        {
            *instance.paused_until.lock().unwrap() = previous.paused_until.lock().unwrap().take();
        }
        instances.insert(handle.into(), instance);
        Ok(LoadInstanceResponse {
            meta: InstanceMeta {
                name: Some("Meting 音源".into()),
                description: Some(format!("Meting API ({})", base.host_str().unwrap_or(""))),
                version: Some(env!("CARGO_PKG_VERSION").into()),
                homepage: Some("https://github.com/metowolf/Meting-API".into()),
                ..Default::default()
            },
            capabilities,
        })
    }

    pub fn unload_instance(&self, handle: &str) {
        self.instances.lock().unwrap().remove(handle);
    }

    pub async fn music_url_with<F, Fut>(
        &self,
        handle: &str,
        r: MusicUrlRequest,
        send: F,
    ) -> PluginResult<MusicUrlResponse>
    where
        F: Fn(Request, OutboundRequestOptions) -> Fut,
        Fut: Future<Output = Result<OutboundResponse, OutboundError>>,
    {
        let i = self.instance(handle)?;
        self.check(&i, &r.track.platform, &r.track.key, Some(r.quality), false)?;
        let br = if i.send_br { Some(br(r.quality)) } else { None };
        let url = i.url(&r.track.platform, "url", &r.track.key, br);
        let (url, actual) = self.fetch_url(&i, url, r.quality, &send).await?;
        validate_direct_url(&url, &i.token)?;
        let out = MusicUrlResponse {
            url: url.to_string(),
            quality: actual,
        };
        out.validate()
            .map_err(|_| err(ErrorCode::InvalidResponse, "Meting 返回无效播放地址"))?;
        if !i.token.is_empty() && out.url.contains(&i.token) {
            return Err(err(ErrorCode::InvalidResponse, "播放地址包含敏感凭据"));
        }
        Ok(out)
    }

    pub async fn lyric_with<F, Fut>(
        &self,
        handle: &str,
        r: TrackMediaRequest,
        send: F,
    ) -> PluginResult<Lyrics>
    where
        F: Fn(Request, OutboundRequestOptions) -> Fut,
        Fut: Future<Output = Result<OutboundResponse, OutboundError>>,
    {
        let i = self.instance(handle)?;
        self.check(&i, &r.track.platform, &r.track.key, None, true)?;
        let u = i.url(&r.track.platform, "lrc", &r.track.key, None);
        let value = self.fetch_data(&i, u, "lrc", 2, &send).await?;
        let lyrics = parse_lyrics(value)?;
        lyrics
            .validate()
            .map_err(|_| err(ErrorCode::NotFound, "歌词为空"))?;
        Ok(lyrics)
    }

    pub async fn pic_with<F, Fut>(
        &self,
        handle: &str,
        r: TrackMediaRequest,
        send: F,
    ) -> PluginResult<PicResponse>
    where
        F: Fn(Request, OutboundRequestOptions) -> Fut,
        Fut: Future<Output = Result<OutboundResponse, OutboundError>>,
    {
        let i = self.instance(handle)?;
        self.check(&i, &r.track.platform, &r.track.key, None, false)?;
        if !i.pic {
            return Err(err(ErrorCode::Unsupported, "未启用封面"));
        }
        let u = i.url(&r.track.platform, "pic", &r.track.key, None);
        let (url, _) = self.fetch_url(&i, u, Quality::K128, &send).await?;
        validate_direct_url(&url, &i.token)?;
        let response = PicResponse {
            url: url.to_string(),
        };
        MusicUrlResponse {
            url: response.url.clone(),
            quality: None,
        }
        .validate()
        .map_err(|_| err(ErrorCode::InvalidResponse, "Meting 返回无效封面地址"))?;
        if !i.token.is_empty() && response.url.contains(&i.token) {
            return Err(err(ErrorCode::InvalidResponse, "封面地址包含敏感凭据"));
        }
        Ok(response)
    }

    fn instance(&self, h: &str) -> PluginResult<Arc<Instance>> {
        self.instances
            .lock()
            .unwrap()
            .get(h)
            .cloned()
            .ok_or_else(|| err(ErrorCode::InstanceNotLoaded, "实例未装载"))
    }

    fn check(
        &self,
        i: &Instance,
        p: &str,
        key: &str,
        q: Option<Quality>,
        lyric: bool,
    ) -> PluginResult<()> {
        if !validate_track_key(key) {
            return Err(err(ErrorCode::BadRequest, "曲目键无效"));
        }
        if !i.platforms.contains(p) {
            return Err(err(ErrorCode::Unsupported, "平台未启用"));
        }
        if lyric && !i.lyric {
            return Err(err(ErrorCode::Unsupported, "未启用歌词"));
        }
        if q.is_some_and(|x| x.rank() > i.max.rank()) {
            return Err(err(ErrorCode::NoQuality, "请求音质超过实例上限"));
        }
        let mut guard = i.paused_until.lock().unwrap();
        if let Some(pause) = guard.as_ref() {
            if pause.until <= Instant::now() {
                *guard = None;
            } else {
                let mut error = err(pause.code.clone(), pause.message);
                error.reason = pause.reason.map(str::to_owned);
                error.retry_after_ms = Some(
                    pause
                        .until
                        .saturating_duration_since(Instant::now())
                        .as_millis()
                        .max(1) as u64,
                );
                return Err(error);
            }
        }
        Ok(())
    }

    async fn fetch_url<F, Fut>(
        &self,
        i: &Instance,
        mut url: Url,
        q: Quality,
        send: &F,
    ) -> PluginResult<(Url, Option<Quality>)>
    where
        F: Fn(Request, OutboundRequestOptions) -> Fut,
        Fut: Future<Output = Result<OutboundResponse, OutboundError>>,
    {
        let mut normalized = 0;
        loop {
            let response = self.send(i, url.clone(), send).await?;
            if response.status.is_redirection() {
                let loc = response
                    .headers
                    .get(header::LOCATION)
                    .and_then(|x| x.to_str().ok())
                    .ok_or_else(|| err(ErrorCode::InvalidResponse, "重定向缺少有效 Location"))?;
                let mut next = url
                    .join(loc)
                    .map_err(|_| err(ErrorCode::InvalidResponse, "重定向地址无效"))?;
                if same_interface(&url, &next) && next.query().is_none() {
                    next.set_query(url.query());
                }
                if is_https_downgrade(&url, &next) {
                    return Err(err(ErrorCode::InvalidResponse, "拒绝 HTTPS 降级重定向"));
                }
                if same_interface(&url, &next) {
                    if normalized >= 1 {
                        return Err(err(ErrorCode::Upstream, "Meting 接口重定向循环"));
                    }
                    url = next;
                    normalized += 1;
                    continue;
                }
                return Ok((next, None));
            }
            let value = self.parse_response(response, i, "url")?;
            let (link, actual) = json_url(&value)
                .ok_or_else(|| err(ErrorCode::NotFound, "Meting 未返回播放地址"))?;
            let url =
                Url::parse(&link).map_err(|_| err(ErrorCode::InvalidResponse, "播放地址无效"))?;
            return Ok((url, actual.filter(|x| x.rank() <= q.rank())));
        }
    }

    async fn fetch_data<F, Fut>(
        &self,
        i: &Instance,
        mut url: Url,
        kind: &str,
        max_redirects: usize,
        send: &F,
    ) -> PluginResult<Value>
    where
        F: Fn(Request, OutboundRequestOptions) -> Fut,
        Fut: Future<Output = Result<OutboundResponse, OutboundError>>,
    {
        for n in 0..=max_redirects {
            let response = self.send(i, url.clone(), send).await?;
            if response.status.is_redirection() {
                let loc = response
                    .headers
                    .get(header::LOCATION)
                    .and_then(|x| x.to_str().ok())
                    .ok_or_else(|| err(ErrorCode::InvalidResponse, "重定向缺少有效 Location"))?;
                let mut next = url
                    .join(loc)
                    .map_err(|_| err(ErrorCode::InvalidResponse, "重定向地址无效"))?;
                if same_interface(&url, &next) && next.query().is_none() {
                    next.set_query(url.query());
                }
                if is_https_downgrade(&url, &next) {
                    return Err(err(ErrorCode::InvalidResponse, "拒绝 HTTPS 降级重定向"));
                }
                if same_interface(&url, &next) && n < max_redirects {
                    url = next;
                    continue;
                }
                return Err(err(ErrorCode::InvalidResponse, "上游返回非规范化重定向"));
            }
            return self.parse_response(response, i, kind);
        }
        Err(err(ErrorCode::Upstream, "重定向次数超限"))
    }

    async fn send<F, Fut>(&self, i: &Instance, url: Url, send: &F) -> PluginResult<OutboundResponse>
    where
        F: Fn(Request, OutboundRequestOptions) -> Fut,
        Fut: Future<Output = Result<OutboundResponse, OutboundError>>,
    {
        let mut req = Request::new(Method::GET, url);
        req.headers_mut().insert(
            header::ACCEPT,
            header::HeaderValue::from_static("application/json, text/plain, */*"),
        );
        send(
            req,
            OutboundRequestOptions {
                insecure: i.insecure,
                max_redirects: 0,
                return_last_redirect: true,
                use_request_host: false,
            },
        )
        .await
        .map_err(map_outbound)
    }

    fn parse_response(&self, r: OutboundResponse, i: &Instance, kind: &str) -> PluginResult<Value> {
        status_error(&r.status, r.headers.get(header::RETRY_AFTER), i)?;
        if r.body.len() > MAX_BODY {
            return Err(err(ErrorCode::InvalidResponse, "Meting 响应过大"));
        }
        let ct = r
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|x| x.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ct.starts_with("text/html")
            || ["audio/", "video/", "image/", "application/octet-stream"]
                .iter()
                .any(|x| ct.starts_with(x))
        {
            return Err(err(
                ErrorCode::InvalidResponse,
                "上游返回媒体二进制而非地址",
            ));
        }
        if r.body.is_empty() {
            return Err(err(ErrorCode::NotFound, "上游响应为空"));
        }
        if let Ok(v) = serde_json::from_slice::<Value>(&r.body) {
            if let Some(code) = business_error(&v) {
                return Err(err(code, "Meting 返回业务错误"));
            }
            return Ok(v);
        }
        let text = String::from_utf8_lossy(&r.body).trim().to_owned();
        if text.is_empty() {
            return Err(err(ErrorCode::NotFound, "上游响应为空"));
        }
        if kind == "lrc" {
            let lower = text.to_ascii_lowercase();
            if lower.starts_with("<!doctype") || lower.starts_with("<html") {
                return Err(err(ErrorCode::InvalidResponse, "上游返回 HTML 错误页"));
            }
        }
        if kind == "lrc" {
            return Ok(Value::String(text));
        }
        if (text.starts_with("http://") || text.starts_with("https://"))
            && !text.chars().any(char::is_whitespace)
        {
            return Ok(serde_json::json!({"url":text}));
        }
        Err(err(ErrorCode::InvalidResponse, "无法解析 Meting 响应"))
    }
}

#[async_trait]
impl SourcePlugin for MetingPlugin {
    async fn load(
        &self,
        ctx: &PluginContext,
        handle: &str,
        req: LoadInstanceRequest,
    ) -> PluginResult<LoadInstanceResponse> {
        let result = self.load_instance(handle, req);
        if let Err(ref e) = result {
            ctx.log(
                LogLevel::Warn,
                format!(
                    "Meting load 失败: platform=unknown code={}",
                    e.code.as_str()
                ),
            );
        }
        result
    }

    async fn unload(&self, _ctx: &PluginContext, handle: &str) -> PluginResult<()> {
        self.unload_instance(handle);
        Ok(())
    }

    async fn music_url(
        &self,
        ctx: &PluginContext,
        handle: &str,
        request: MusicUrlRequest,
    ) -> PluginResult<MusicUrlResponse> {
        let platform = request.track.platform.clone();
        let result = self
            .music_url_with(handle, request, |request, options| async move {
                ctx.http().execute_with_options(request, options).await
            })
            .await;
        if let Err(ref e) = result {
            ctx.log(
                LogLevel::Warn,
                format!(
                    "Meting music_url 失败: platform={platform} code={}",
                    e.code.as_str()
                ),
            );
        }
        result
    }

    async fn lyric(
        &self,
        ctx: &PluginContext,
        handle: &str,
        request: TrackMediaRequest,
    ) -> PluginResult<Lyrics> {
        let platform = request.track.platform.clone();
        let result = self
            .lyric_with(handle, request, |request, options| async move {
                ctx.http().execute_with_options(request, options).await
            })
            .await;
        if let Err(ref e) = result {
            ctx.log(
                LogLevel::Warn,
                format!(
                    "Meting lyric 失败: platform={platform} code={}",
                    e.code.as_str()
                ),
            );
        }
        result
    }

    async fn pic(
        &self,
        ctx: &PluginContext,
        handle: &str,
        request: TrackMediaRequest,
    ) -> PluginResult<PicResponse> {
        let platform = request.track.platform.clone();
        let result = self
            .pic_with(handle, request, |request, options| async move {
                ctx.http().execute_with_options(request, options).await
            })
            .await;
        if let Err(ref e) = result {
            ctx.log(
                LogLevel::Warn,
                format!(
                    "Meting pic 失败: platform={platform} code={}",
                    e.code.as_str()
                ),
            );
        }
        result
    }
}

fn validate_direct_url(url: &Url, token: &str) -> PluginResult<()> {
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || (!token.is_empty() && url.as_str().contains(token))
    {
        return Err(err(ErrorCode::InvalidResponse, "上游返回不安全的媒体地址"));
    }
    Ok(())
}

fn is_https_downgrade(a: &Url, b: &Url) -> bool {
    a.scheme() == "https"
        && b.scheme() == "http"
        && a.host_str()
            .zip(b.host_str())
            .is_some_and(|(x, y)| x.eq_ignore_ascii_case(y))
}

fn same_interface(a: &Url, b: &Url) -> bool {
    let asame = a.scheme() == b.scheme();
    let upgrade = a.scheme() == "http" && b.scheme() == "https";
    (asame || upgrade)
        && a.host_str()
            .zip(b.host_str())
            .is_some_and(|(x, y)| x.eq_ignore_ascii_case(y))
        && (a.port_or_known_default() == b.port_or_known_default()
            || (upgrade
                && a.port_or_known_default() == Some(80)
                && b.port_or_known_default() == Some(443)))
        && a.path().trim_end_matches('/') == b.path().trim_end_matches('/')
}
fn br(q: Quality) -> &'static str {
    match q {
        Quality::K128 => "128",
        Quality::K192 => "192",
        Quality::K320 => "320",
        Quality::Flac => "740",
        _ => "999",
    }
}
fn json_url(v: &Value) -> Option<(String, Option<Quality>)> {
    let x = if v.is_array() {
        v.get(0)?
    } else if v.get("data").is_some() {
        let d = v.get("data")?;
        if d.is_array() { d.get(0)? } else { d }
    } else {
        v
    };
    let u = value(x, "url")?.trim();
    if u.is_empty() {
        return None;
    }
    let q = ["br", "bitrate", "quality", "level"]
        .iter()
        .find_map(|k| x.get(k).and_then(parse_quality_value));
    Some((u.into(), q))
}
fn parse_quality_value(v: &Value) -> Option<Quality> {
    let n = v
        .as_u64()
        .or_else(|| v.as_str()?.trim().parse::<u64>().ok());
    if let Some(n) = n {
        if n == 0 {
            return None;
        }
        let kbps = if n >= 64_000 { n / 1000 } else { n };
        return Some(match kbps {
            64..=160 => Quality::K128,
            161..=256 => Quality::K192,
            257..=400 => Quality::K320,
            401..=998 => Quality::Flac,
            999..=10_000 => Quality::Flac24bit,
            _ => return None,
        });
    }
    match v.as_str()?.trim().to_ascii_lowercase().as_str() {
        "128" | "128k" | "standard" => Some(Quality::K128),
        "192" | "192k" | "higher" => Some(Quality::K192),
        "320" | "320k" | "exhigh" => Some(Quality::K320),
        "740" | "740k" | "flac" | "lossless" | "sq" => Some(Quality::Flac),
        "999" | "999k" | "flac24bit" | "hires" | "hi-res" | "hr" => Some(Quality::Flac24bit),
        _ => None,
    }
}

fn parse_lyrics(v: Value) -> PluginResult<Lyrics> {
    if let Some(s) = v.as_str() {
        return Ok(Lyrics {
            lyric: s.into(),
            tlyric: None,
            rlyric: None,
            lxlyric: None,
        });
    }
    let x = if let Some(array) = v.as_array() {
        array
            .first()
            .ok_or_else(|| err(ErrorCode::NotFound, "歌词为空"))?
    } else {
        v.get("data").unwrap_or(&v)
    };
    let x = if let Some(array) = x.as_array() {
        array
            .first()
            .ok_or_else(|| err(ErrorCode::NotFound, "歌词为空"))?
    } else {
        x
    };
    let lyric = value(x, "lyric").or_else(|| value(x, "lrc")).unwrap_or("");
    let tlyric = value(x, "tlyric")
        .or_else(|| value(x, "tlrc"))
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);
    Ok(Lyrics {
        lyric: lyric.into(),
        tlyric,
        rlyric: None,
        lxlyric: None,
    })
}
fn business_error(v: &Value) -> Option<ErrorCode> {
    let code = v.get("code").and_then(|x| {
        x.as_i64()
            .or_else(|| x.as_str()?.trim().parse::<i64>().ok())
    });
    match code? {
        0 | 200 => None,
        401 | 403 => Some(ErrorCode::Auth),
        429 => Some(ErrorCode::RateLimited),
        400 | 422 => Some(ErrorCode::BadRequest),
        404 | 410 => Some(ErrorCode::NotFound),
        500..=599 => Some(ErrorCode::Upstream),
        _ => Some(ErrorCode::NotFound),
    }
}

fn status_error(
    s: &StatusCode,
    retry: Option<&header::HeaderValue>,
    i: &Instance,
) -> PluginResult<()> {
    if s.is_success() {
        return Ok(());
    }
    let (code, msg) = match s.as_u16() {
        401 | 403 => (ErrorCode::Auth, "Meting 鉴权失败"),
        429 => (ErrorCode::RateLimited, "Meting 请求受限"),
        400 | 422 => (ErrorCode::BadRequest, "Meting 请求无效"),
        404 | 410 => (ErrorCode::NotFound, "Meting 未找到资源"),
        503 => (ErrorCode::Upstream, "Meting 服务暂不可用"),
        500..=599 => (ErrorCode::Upstream, "Meting 上游错误"),
        _ => (ErrorCode::Upstream, "Meting HTTP 错误"),
    };
    let mut e = err(code, msg);
    if s.as_u16() == 503 {
        e.reason = Some(reason::SERVICE_UNAVAILABLE.into());
    }
    let retry_seconds = retry.and_then(retry_after_secs);
    let should_pause = s.as_u16() == 429 || (s.as_u16() == 503 && retry_seconds.is_some());
    if should_pause {
        let sec = retry_seconds.unwrap_or(60).clamp(5, 3600);
        e.retry_after_ms = Some(sec * 1000);
        *i.paused_until.lock().unwrap() = Some(Pause {
            until: Instant::now() + Duration::from_secs(sec),
            code: if s.as_u16() == 503 {
                ErrorCode::Upstream
            } else {
                ErrorCode::RateLimited
            },
            reason: (s.as_u16() == 503).then_some(reason::SERVICE_UNAVAILABLE),
            message: if s.as_u16() == 503 {
                "Meting 服务暂不可用"
            } else {
                "Meting 请求受限"
            },
        });
    }
    Err(e)
}

fn retry_after_secs(value: &header::HeaderValue) -> Option<u64> {
    let value = value.to_str().ok()?;
    value.parse::<u64>().ok().or_else(|| {
        httpdate::parse_http_date(value)
            .ok()
            .and_then(|date| date.duration_since(SystemTime::now()).ok())
            .map(|duration| duration.as_secs())
    })
}
fn map_outbound(e: OutboundError) -> PluginError {
    match e {
        OutboundError::Timeout => err(ErrorCode::Timeout, "Meting 请求超时"),
        OutboundError::PrivateAddress => {
            let mut e = err(ErrorCode::Upstream, "上游地址被网络策略拒绝");
            e.reason = Some(reason::PRIVATE_ADDRESS.into());
            e
        }
        OutboundError::BodyTooLarge(_) => err(ErrorCode::InvalidResponse, "Meting 响应过大"),
        _ => err(ErrorCode::Upstream, "Meting 出站请求失败"),
    }
}
#[cfg(test)]
mod tests;
