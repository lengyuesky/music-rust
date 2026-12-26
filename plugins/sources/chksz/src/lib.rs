//! ChKSz 兜底音源：只做一次取链与凭据暂停，不重试、不探测音频、不缓存地址。

use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

use lxsc_plugin_sdk::{
    LogLevel, OutboundError, OutboundResponse, PluginContext, PluginResult, SourcePlugin,
    async_trait,
};
use lxsc_proto::{
    ErrorCode, PluginError, Quality,
    source::{
        InstanceCapability, InstanceMeta, LoadInstanceRequest, LoadInstanceResponse,
        MusicUrlRequest, MusicUrlResponse, SourceAction, reason,
    },
    validate_track_key,
};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::{Method, Request, Url, header};
use serde_json::Value;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// 正式可执行文件的固定基址，不从设置、实例字段或环境变量读取。
pub const DEFAULT_BASE_URL: &str = "https://api.chksz.com";
const MAX_RESPONSE_BYTES: usize = 1 << 20;
const AUTH_BLOCK: Duration = Duration::from_secs(10 * 60);
const LIMIT_BLOCK: Duration = Duration::from_secs(5 * 60);
const MAX_BLOCK: Duration = Duration::from_secs(60 * 60);
/// ChKSz 每日额度按中国标准时间（UTC+8）零点结算。
const QUOTA_RESET_OFFSET_SECS: u64 = 8 * 60 * 60;
const DAY_SECS: u64 = 24 * 60 * 60;
const NATIVE_QUALITIES: [Quality; 5] = [
    Quality::K128,
    Quality::K320,
    Quality::Flac,
    Quality::Flac24bit,
    Quality::Master,
];
// Go 的 url.QueryEscape 保留 ~、转义 *，与表单编码器的默认规则略有不同。
const QUERY_ESCAPE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

/// 插件状态按装载句柄隔离；装载成功后才整体替换旧实例。
pub struct ChkszPlugin {
    base_url: String,
    instances: Mutex<HashMap<String, Arc<ChkszClient>>>,
}

impl Default for ChkszPlugin {
    fn default() -> Self {
        Self::with_base_url(DEFAULT_BASE_URL)
    }
}

impl ChkszPlugin {
    /// 仅库使用者可注入基址，便于以本地假上游验证协议。
    pub fn with_base_url(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            instances: Mutex::default(),
        }
    }
}

#[async_trait]
impl SourcePlugin for ChkszPlugin {
    async fn load(
        &self,
        _ctx: &PluginContext,
        handle: &str,
        request: LoadInstanceRequest,
    ) -> PluginResult<LoadInstanceResponse> {
        if request.payload_b64.is_some() {
            return Err(fail(ErrorCode::LoadFailed, "ChKSz 实例不接收主体内容"));
        }
        let key = request
            .fields
            .get("apiKey")
            .and_then(Value::as_str)
            .ok_or_else(|| fail(ErrorCode::LoadFailed, "缺少字符串类型的 ChKSz API 密钥"))?;
        let client = ChkszClient::new(&self.base_url, key)?;
        {
            let mut instances = self.instances.lock().unwrap();
            // 同句柄重复装载相同密钥不清除暂停；真正更换密钥才立即恢复。
            if instances
                .get(handle)
                .is_none_or(|old| old.api_key != client.api_key)
            {
                instances.insert(handle.into(), Arc::new(client));
            }
        }
        Ok(LoadInstanceResponse {
            meta: InstanceMeta {
                name: Some("ChKSz API".into()),
                description: Some("只为网易云、QQ 音乐和酷狗提供兜底播放地址".into()),
                version: Some(VERSION.into()),
                homepage: Some(DEFAULT_BASE_URL.into()),
                ..InstanceMeta::default()
            },
            capabilities: ["wy", "tx", "kg"]
                .into_iter()
                .map(|platform| InstanceCapability {
                    platform: platform.into(),
                    actions: vec![SourceAction::MusicUrl],
                    // 只声明上游原生档位，不把 192k 或顶级档位别名冒充独立能力。
                    qualities: NATIVE_QUALITIES.to_vec(),
                })
                .collect(),
        })
    }

    async fn unload(&self, _ctx: &PluginContext, handle: &str) -> PluginResult<()> {
        self.instances.lock().unwrap().remove(handle);
        // 进行中的 future 由 SDK 的句柄取消机制中止。
        Ok(())
    }

    async fn music_url(
        &self,
        ctx: &PluginContext,
        handle: &str,
        request: MusicUrlRequest,
    ) -> PluginResult<MusicUrlResponse> {
        let client = self.instances.lock().unwrap().get(handle).cloned();
        let result = match client {
            Some(client) => {
                client
                    .resolve_inner(&request, |request| async move {
                        ctx.http().execute(request).await
                    })
                    .await
            }
            None => Err(fail(ErrorCode::InstanceNotLoaded, "ChKSz 实例未装载").into()),
        };
        result.map_err(|error| {
            ctx.log(LogLevel::Warn, error.warning(&request));
            error.error
        })
    }
}

/// 一个已验证密钥的取链客户端；不实现 Debug，避免凭据进入诊断。
pub struct ChkszClient {
    base_url: String,
    api_key: String,
    pause: Mutex<Option<Pause>>,
    // 暂停按单调时钟计算；仅解析 HTTP 日期格式的 Retry-After 时用墙上时钟。
    clock: Arc<dyn Fn() -> (Instant, SystemTime) + Send + Sync>,
}

#[derive(Clone, Copy)]
enum PauseReason {
    Auth,
    RateLimited,
    Quota,
}

struct Pause {
    until: Instant,
    reason: PauseReason,
}

impl Pause {
    fn error(&self, now: Instant) -> PluginError {
        let mut error = match self.reason {
            PauseReason::Auth => return fail(ErrorCode::Auth, "ChKSz API 密钥无效或已失效"),
            PauseReason::RateLimited => {
                fail(ErrorCode::RateLimited, "ChKSz API 请求受限或调用过于频繁")
            }
            PauseReason::Quota => with_reason(
                fail(ErrorCode::RateLimited, "ChKSz API 免费与付费额度均已用尽"),
                reason::QUOTA_EXHAUSTED,
            ),
        };
        // 暂停期间报告剩余时长，不因重复取链把暂停窗口重新续期。
        let remaining = self.until.saturating_duration_since(now);
        error.retry_after_ms = Some(remaining.as_millis().max(1) as u64);
        error
    }
}

impl ChkszClient {
    pub fn new(base_url: impl Into<String>, api_key: &str) -> PluginResult<Self> {
        // 与 Go 设置一致：先去除首尾空白，再验证可见 ASCII；实例密钥不得为空。
        let api_key = api_key.trim();
        if api_key.is_empty()
            || api_key.len() > 256
            || !api_key.bytes().all(|byte| (b'!'..=b'~').contains(&byte))
        {
            return Err(fail(
                ErrorCode::LoadFailed,
                "ChKSz API 密钥须为 1–256 字节的可见 ASCII 字符",
            ));
        }
        Ok(Self {
            base_url: base_url.into(),
            api_key: api_key.into(),
            pause: Mutex::default(),
            clock: Arc::new(|| (Instant::now(), SystemTime::now())),
        })
    }

    /// 执行器由调用方提供；正式插件始终传入 PluginContext 的受限出站客户端。
    /// 本地测试可传入按 allowPrivate=true 配置的 SDK OutboundClient，不依赖公网。
    pub async fn resolve<F, Fut>(
        &self,
        request: &MusicUrlRequest,
        execute: F,
    ) -> PluginResult<MusicUrlResponse>
    where
        F: FnOnce(Request) -> Fut,
        Fut: Future<Output = Result<OutboundResponse, OutboundError>>,
    {
        self.resolve_inner(request, execute)
            .await
            .map_err(|error| error.error)
    }

    async fn resolve_inner<F, Fut>(
        &self,
        request: &MusicUrlRequest,
        execute: F,
    ) -> Result<MusicUrlResponse, ResolveError>
    where
        F: FnOnce(Request) -> Fut,
        Fut: Future<Output = Result<OutboundResponse, OutboundError>>,
    {
        let (path, id_parameter, quality_parameter, native_quality) =
            match request.track.platform.as_str() {
                "wy" => (
                    "/api/163_music",
                    "id",
                    "level",
                    netease_level(request.quality),
                ),
                "tx" => ("/api/qq_music", "mid", "size", native_size(request.quality)),
                "kg" => (
                    "/api/kugou_music",
                    "id",
                    "size",
                    native_size(request.quality),
                ),
                _ => {
                    return Err(fail(ErrorCode::NotFound, "ChKSz API 不支持该曲目的平台").into());
                }
            };
        if !validate_track_key(&request.track.key) {
            return Err(fail(ErrorCode::NotFound, "ChKSz API 缺少可用的平台曲目键").into());
        }
        let (now, _) = (self.clock)();
        if let Some(pause) = self.pause.lock().unwrap().as_ref()
            && now < pause.until
        {
            return Err(pause.error(now).into());
        }
        // Go Info.Key：wy/tx 使用 songmid，kg 使用大写 hash；协议 Track.key 已承载它。
        // 不从 extra 的 songId 等别的字段猜测，避免 QQ 的数字 songId 被误用为 songmid。
        let id = if request.track.platform == "kg" {
            request.track.key.to_ascii_uppercase()
        } else {
            request.track.key.clone()
        };
        let base = self.base_url.trim_end_matches('/');
        let base = if base.is_empty() {
            DEFAULT_BASE_URL
        } else {
            base
        };
        let mut url = Url::parse(&format!("{base}{path}"))
            .map_err(|_| fail(ErrorCode::Upstream, "ChKSz API 请求地址无效"))?;
        let query = [
            ("apikey", self.api_key.as_str()),
            (id_parameter, id.as_str()),
            (quality_parameter, native_quality),
            ("type", "json"),
        ]
        .into_iter()
        .map(|(key, value)| format!("{key}={}", query_escape(value)))
        .collect::<Vec<_>>()
        .join("&");
        url.set_query(Some(&query));
        let mut outgoing = Request::new(Method::GET, url);
        outgoing.headers_mut().insert(
            header::ACCEPT,
            header::HeaderValue::from_static("application/json"),
        );
        let response = execute(outgoing).await.map_err(|error| {
            let category = match &error {
                OutboundError::PrivateAddress => "private_address",
                OutboundError::Timeout => "timeout",
                OutboundError::Dns(_) | OutboundError::NoAddress => "dns",
                OutboundError::BodyTooLarge(_) => "body_too_large",
                _ => "transport",
            };
            let error = match error {
                OutboundError::BodyTooLarge(_) => invalid_response(),
                // 常见于代理软件 fake-ip：域名被解析到 198.18.0.0/15 等保留地址。
                OutboundError::PrivateAddress => with_reason(
                    fail(
                        ErrorCode::Upstream,
                        "ChKSz API 域名解析到私网或保留地址，已被出站安全策略拦截",
                    ),
                    reason::PRIVATE_ADDRESS,
                ),
                // 不格式化底层错误：其正文、地址和代理凭据均不可信。
                _ => fail(ErrorCode::Upstream, "ChKSz API 暂不可用"),
            };
            ResolveError::category(error, category)
        })?;
        if response.body.len() > MAX_RESPONSE_BYTES {
            return Err(ResolveError::category(invalid_response(), "body_too_large"));
        }
        let status = response.status.as_u16();
        if status != 200 {
            return Err(ResolveError {
                error: self.status_error(i64::from(status), &response),
                detail: FailureDetail::HttpStatus(status),
            });
        }
        let body: Value = serde_json::from_slice(&response.body)
            .map_err(|_| ResolveError::category(invalid_response(), "invalid_json"))?;
        if let Some(code) = body.get("code").and_then(json_int)
            && code != 200
        {
            return Err(ResolveError {
                error: self.status_error(code, &response),
                detail: FailureDetail::BizCode(code),
            });
        }
        self.parse(request, &body)
    }

    fn status_error(&self, status: i64, response: &OutboundResponse) -> PluginError {
        let (_, wall) = (self.clock)();
        let retry = retry_after(
            response
                .headers
                .get(header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok()),
            wall,
        );
        match status {
            401 => self.block(PauseReason::Auth, AUTH_BLOCK),
            // 免费与付费额度均已用尽：暂停到北京时间次日零点额度重置，仍受一小时上限约束，
            // 中途兑换付费额度后最多一小时即可自行恢复，期间每小时至多再探测一次。
            402 => self.block(
                PauseReason::Quota,
                retry.unwrap_or_else(|| until_quota_reset(wall)),
            ),
            403 | 429 => self.block(PauseReason::RateLimited, retry.unwrap_or(LIMIT_BLOCK)),
            // Go 无法区分歌曲不存在、无版权与该档位不可用，只否定这次曲目+音质。
            400 | 404 => no_quality(),
            // 管理员停用或某平台链路熔断；只影响该平台，不暂停整个实例。
            503 => with_reason(
                fail(ErrorCode::Upstream, "ChKSz API 服务暂停或正在熔断恢复"),
                reason::SERVICE_UNAVAILABLE,
            ),
            _ => fail(ErrorCode::Upstream, "ChKSz API 暂不可用"),
        }
    }

    fn block(&self, reason: PauseReason, wait: Duration) -> PluginError {
        let (now, _) = (self.clock)();
        let pause = Pause {
            until: now + wait.min(MAX_BLOCK),
            reason,
        };
        let error = pause.error(now);
        let mut current = self.pause.lock().unwrap();
        if current.as_ref().is_none_or(|old| pause.until > old.until) {
            *current = Some(pause);
        }
        error
    }

    fn parse(
        &self,
        request: &MusicUrlRequest,
        body: &Value,
    ) -> Result<MusicUrlResponse, ResolveError> {
        if !body.is_object() && !body.is_null() {
            return Err(invalid_response().into());
        }
        let data = body.get("data").filter(|value| value.is_object());
        let (address, declared) = if request.track.platform == "wy" {
            // 嵌套对象存在就只采用它；其它类型的 data 是兼容性附加字段。
            let fields = data.unwrap_or(body);
            (
                fields.get("url"),
                fields
                    .get("level")
                    .and_then(Value::as_str)
                    .and_then(level_quality),
            )
        } else {
            (
                body.get("url")
                    .filter(|value| !value.is_null())
                    .or_else(|| data.and_then(|value| value.get("url"))),
                body.get("bitrate")
                    .or_else(|| data.and_then(|value| value.get("bitrate")))
                    .and_then(bitrate_quality),
            )
        };
        // 可选音质字段可以忽略坏类型，但采用的 URL 不能把坏类型当成无地址。
        let address = match address {
            Some(Value::String(address)) => address.trim(),
            None | Some(Value::Null) => "",
            _ => return Err(invalid_response().into()),
        };
        if address.is_empty() {
            return Err(ResolveError::category(no_quality(), "empty_url"));
        }
        let actual = declared.unwrap_or_else(|| {
            // 与 Go 一致：未声明实际档位时，记录实际向接口请求的档位。
            if request.quality == Quality::K192 {
                Quality::K128
            } else if request.quality.rank() == 6 {
                Quality::Master
            } else {
                request.quality
            }
        });
        // 上游偶尔返回更高档地址；不谎报超过请求的音质，避免宿主误拒可用地址。
        let actual = if actual.rank() > request.quality.rank() {
            request.quality
        } else {
            actual
        };
        let result = MusicUrlResponse {
            url: address.into(),
            quality: (actual != request.quality).then_some(actual),
        };
        if result.validate().is_err() || !valid_percent_escapes(address) {
            return Err(invalid_response().into());
        }
        let parsed = Url::parse(address).map_err(|_| invalid_response())?;
        if !matches!(parsed.scheme(), "http" | "https") || !parsed.has_host() {
            return Err(invalid_response().into());
        }
        if self.leaks_key(address, &parsed) {
            return Err(ResolveError::category(
                fail(
                    ErrorCode::InvalidResponse,
                    "ChKSz API 返回的播放地址包含密钥，已拒绝交付",
                ),
                "key_leak",
            ));
        }
        Ok(result)
    }

    fn leaks_key(&self, address: &str, parsed: &Url) -> bool {
        // 短密钥只比对查询参数值，避免它恰好是普通域名或路径的子串而误伤。
        (self.api_key.len() >= 8
            && (address.contains(&self.api_key) || address.contains(&query_escape(&self.api_key))))
            || parsed.query_pairs().any(|(_, value)| value == self.api_key)
    }
}

// 诊断只持有固定类别或整数状态码，结构上排除请求、直链、密钥及响应正文。
enum FailureDetail {
    Category(&'static str),
    HttpStatus(u16),
    BizCode(i64),
}
struct ResolveError {
    error: PluginError,
    detail: FailureDetail,
}
impl ResolveError {
    fn category(error: PluginError, category: &'static str) -> Self {
        Self {
            error,
            detail: FailureDetail::Category(category),
        }
    }
    fn warning(&self, request: &MusicUrlRequest) -> String {
        // 非支持平台可能来自任意调用方，不能把其原值带入日志。
        let platform = match request.track.platform.as_str() {
            "wy" => "wy",
            "tx" => "tx",
            "kg" => "kg",
            _ => "unsupported",
        };
        let detail = match self.detail {
            FailureDetail::Category(category) => category.into(),
            FailureDetail::HttpStatus(status) => format!("http_status={status}"),
            FailureDetail::BizCode(code) => format!("biz_code={code}"),
        };
        format!(
            "ChKSz 取链失败 platform={platform} quality={} {detail}",
            request.quality
        )
    }
}
impl From<PluginError> for ResolveError {
    fn from(error: PluginError) -> Self {
        let category = match error.code {
            _ if error.reason.as_deref() == Some(reason::QUOTA_EXHAUSTED) => "quota_exhausted",
            ErrorCode::Auth => "auth",
            ErrorCode::RateLimited => "rate_limited",
            ErrorCode::NoQuality => "empty_url",
            ErrorCode::NotFound => "not_found",
            ErrorCode::InvalidResponse => "invalid_response",
            ErrorCode::InstanceNotLoaded => "instance_not_loaded",
            _ => "transport",
        };
        Self::category(error, category)
    }
}

fn json_int(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse().ok(),
        // Go 把 JSON null 反序列化到 int 时得到零，仍作为失败业务码处理。
        Value::Null => Some(0),
        _ => None,
    }
}

fn netease_level(quality: Quality) -> &'static str {
    match quality {
        Quality::K128 | Quality::K192 => "standard",
        Quality::K320 => "exhigh",
        Quality::Flac => "lossless",
        Quality::Flac24bit => "hires",
        Quality::Master | Quality::Atmos | Quality::AtmosPlus | Quality::Dolby => "jymaster",
    }
}

fn native_size(quality: Quality) -> &'static str {
    match quality {
        Quality::K128 | Quality::K192 => "128k",
        Quality::K320 => "320k",
        Quality::Flac => "flac",
        Quality::Flac24bit => "hires",
        Quality::Master | Quality::Atmos | Quality::AtmosPlus | Quality::Dolby => "master",
    }
}

fn level_quality(level: &str) -> Option<Quality> {
    match level.trim().to_ascii_lowercase().as_str() {
        "standard" => Some(Quality::K128),
        "higher" => Some(Quality::K192),
        "exhigh" => Some(Quality::K320),
        "lossless" => Some(Quality::Flac),
        "hires" => Some(Quality::Flac24bit),
        // 将网易云音效档归并为最高原生档，不另造超出协议的档次或能力。
        "jymaster" | "sky" | "jyeffect" => Some(Quality::Master),
        _ => None,
    }
}

fn bitrate_quality(value: &Value) -> Option<Quality> {
    match value {
        Value::String(size) => size_quality(size),
        Value::Number(number) => match number.as_i64()? {
            128 => Some(Quality::K128),
            192 => Some(Quality::K192),
            320 => Some(Quality::K320),
            _ => None,
        },
        _ => None,
    }
}

fn size_quality(size: &str) -> Option<Quality> {
    match size.trim().to_ascii_lowercase().as_str() {
        "128k" | "128" => Some(Quality::K128),
        "192k" | "192" => Some(Quality::K192),
        "320k" | "320" => Some(Quality::K320),
        "flac" => Some(Quality::Flac),
        "hires" => Some(Quality::Flac24bit),
        "master" => Some(Quality::Master),
        _ => None,
    }
}

/// 缺失或无效（非正秒数、过去日期、无法解析）时返回 None，由调用方选择默认暂停时长。
fn retry_after(header: Option<&str>, now: SystemTime) -> Option<Duration> {
    let value = header?;
    if let Ok(seconds) = value.trim().parse::<i64>()
        && seconds > 0
    {
        return Some(Duration::from_secs(
            (seconds as u64).min(MAX_BLOCK.as_secs()),
        ));
    }
    if let Ok(date) = httpdate::parse_http_date(value)
        && let Ok(wait) = date.duration_since(now)
        && !wait.is_zero()
    {
        return Some(wait.min(MAX_BLOCK));
    }
    None
}

/// 距下一个北京时间零点的时长；墙上时钟早于纪元时按一整天处理，再由暂停上限截断。
fn until_quota_reset(now: SystemTime) -> Duration {
    let elapsed = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |value| value.as_secs());
    let into_day = (elapsed + QUOTA_RESET_OFFSET_SECS) % DAY_SECS;
    Duration::from_secs(DAY_SECS - into_day)
}

fn query_escape(value: &str) -> String {
    utf8_percent_encode(value, QUERY_ESCAPE)
        .to_string()
        .replace("%20", "+")
}

// URL 库会保留路径中的非法百分号转义，不能只凭解析成功认定响应合法。
fn valid_percent_escapes(address: &str) -> bool {
    let mut bytes = address.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%'
            && (!bytes.next().is_some_and(|byte| byte.is_ascii_hexdigit())
                || !bytes.next().is_some_and(|byte| byte.is_ascii_hexdigit()))
        {
            return false;
        }
    }
    true
}

fn fail(code: ErrorCode, message: &'static str) -> PluginError {
    PluginError::new(code, message)
}

/// 只附带协议白名单内的固定细分原因，供宿主诊断区分同一错误码下的不同故障。
fn with_reason(mut error: PluginError, reason: &'static str) -> PluginError {
    error.reason = Some(reason.into());
    error
}

fn invalid_response() -> PluginError {
    fail(ErrorCode::InvalidResponse, "ChKSz API 返回无法识别的响应")
}

fn no_quality() -> PluginError {
    fail(
        ErrorCode::NoQuality,
        "ChKSz API 未返回该曲目与音质的可用播放地址",
    )
}

#[cfg(test)]
mod tests;
