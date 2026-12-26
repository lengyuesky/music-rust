//! 洛雪音源的装载与协议适配，不实现竞速、重试、降档或取链缓存。

mod model;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock, Weak},
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use lxsc_jsrt::{
    CallGate, CallOptions, Callbacks, Environment, GateConfig, HttpClient, JsError, RuntimeOptions,
    Script,
};
use lxsc_plugin_sdk::{
    LogLevel, PluginContext, PluginResult, SourcePlugin, async_trait,
    proto::{
        ErrorCode, Lyrics, PicResponse, PluginError, Track, TrackMediaRequest,
        source::{
            InstanceCapability, LoadInstanceRequest, LoadInstanceResponse, MusicUrlRequest,
            MusicUrlResponse, SourceAction,
        },
    },
};
use serde_json::{Value, json};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const PRELUDE: &str = include_str!("../assets/prelude.js");
const MAX_PAYLOAD: usize = 8 * 1024 * 1024;

#[derive(Clone)]
struct Timing {
    load: Duration,
    inited: Duration,
    music: Duration,
    media: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            load: Duration::from_secs(15),
            inited: Duration::from_secs(3),
            music: Duration::from_secs(4),
            media: Duration::from_secs(8),
        }
    }
}

struct Instance {
    environment: Environment,
    capabilities: HashMap<String, model::Capability>,
}

/// 一个插件进程中的全部脚本实例共用一个调用闸，不同句柄使用不同 QuickJS 环境。
pub struct LxSource {
    instances: Mutex<HashMap<String, Arc<Instance>>>,
    operations: Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>,
    gate: CallGate,
    subscribed: OnceLock<()>,
    timing: Timing,
}

impl Default for LxSource {
    fn default() -> Self {
        Self {
            instances: Mutex::default(),
            operations: Mutex::default(),
            gate: CallGate::new(GateConfig::default()).unwrap(),
            subscribed: OnceLock::new(),
            timing: Timing::default(),
        }
    }
}

impl LxSource {
    fn operation(&self, handle: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut operations = self.operations.lock().unwrap();
        operations.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = operations.get(handle).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        operations.insert(handle.into(), Arc::downgrade(&lock));
        lock
    }

    fn configure(&self, ctx: &PluginContext) {
        let _ = self.gate.configure(model::gate_config(&ctx.settings()));
        self.subscribed.get_or_init(|| {
            let gate = self.gate.clone();
            let mut settings = ctx.subscribe_settings();
            tokio::spawn(async move {
                let _ = gate.configure(model::gate_config(&settings.current()));
                while let Ok(settings) = settings.changed().await {
                    let _ = gate.configure(model::gate_config(&settings));
                }
            });
        });
    }

    fn callbacks(ctx: &PluginContext, handle: &str) -> Callbacks {
        let log = ctx.clone();
        let alert = ctx.clone();
        let log_handle = handle.to_owned();
        let alert_handle = handle.to_owned();
        Callbacks {
            log: Some(Arc::new(move |level, message| {
                let level = match level {
                    "error" => LogLevel::Error,
                    "warn" => LogLevel::Warn,
                    "debug" => LogLevel::Debug,
                    _ => LogLevel::Info,
                };
                log.log(level, format!("[洛雪 {log_handle}] {message}"));
            })),
            update_alert: Some(Arc::new(move |payload| {
                alert.log(
                    LogLevel::Warn,
                    format!("[洛雪 {alert_handle}] 脚本更新提示：{payload}"),
                )
            })),
            ..Callbacks::default()
        }
    }

    async fn load_content(
        &self,
        handle: &str,
        request: LoadInstanceRequest,
        http: HttpClient,
        callbacks: Callbacks,
    ) -> PluginResult<LoadInstanceResponse> {
        let call_options = CallOptions::with_timeout(self.timing.load);
        let operation = self.operation(handle);
        let _guard = operation.lock().await;
        // 同一句柄重新装载先撤掉旧内容，失败时也不会继续暴露旧环境。
        self.remove(handle).await?;
        if !request.fields.is_empty() {
            return Err(load_failed("洛雪实例不接收 fields"));
        }
        let encoded = request
            .payload_b64
            .ok_or_else(|| load_failed("缺少音源脚本"))?;
        if encoded.len() > MAX_PAYLOAD.div_ceil(3) * 4 {
            return Err(load_failed("脚本超过 8 MiB 上限"));
        }
        let bytes = STANDARD
            .decode(encoded)
            .map_err(|_| load_failed("payloadB64 不是标准 Base64"))?;
        if bytes.len() > MAX_PAYLOAD {
            return Err(load_failed("脚本超过 8 MiB 上限"));
        }
        let script = String::from_utf8(bytes).map_err(|_| load_failed("脚本必须是 UTF-8 文本"))?;
        if script.trim().is_empty() {
            return Err(load_failed("音源脚本为空"));
        }
        let meta = model::parse_meta(&script);
        let mut script_info = serde_json::to_value(&meta).unwrap();
        script_info["rawScript"] = Value::String(script.clone());
        let script_info = format!(
            "__lx_setScriptInfo({});",
            serde_json::to_string(&script_info).unwrap()
        );
        let environment = Environment::new(
            http,
            RuntimeOptions {
                name: format!("lx-{handle}"),
                gate: self.gate.clone(),
                ..RuntimeOptions::default()
            },
            callbacks,
        )
        .await
        .map_err(load_error)?;
        let inited = environment
            .load_scripts(
                vec![
                    Script::new("prelude.js", PRELUDE),
                    Script::new("script-info.js", script_info),
                    Script::new(format!("source-{handle}.js"), script),
                ],
                call_options,
                Some(self.timing.inited),
            )
            .await
            .map_err(load_error)?
            .ok_or_else(|| load_failed("inited 数据为空"))?;
        let capabilities = model::parse_capabilities(&inited)?;
        let output = capabilities
            .iter()
            .map(|(platform, cap)| InstanceCapability {
                platform: platform.clone(),
                actions: cap.actions.clone(),
                qualities: cap.qualities.clone(),
            })
            .collect::<Vec<_>>();
        let response = LoadInstanceResponse {
            meta,
            capabilities: output,
        };
        response
            .validate()
            .map_err(|_| load_failed("能力声明不符合插件协议"))?;
        self.instances.lock().unwrap().insert(
            handle.into(),
            Arc::new(Instance {
                environment,
                capabilities: capabilities.into_iter().collect(),
            }),
        );
        Ok(response)
    }

    async fn remove(&self, handle: &str) -> PluginResult<()> {
        let instance = self.instances.lock().unwrap().remove(handle);
        if let Some(instance) = instance {
            instance.environment.close().await.map_err(map_error)?;
        }
        Ok(())
    }

    fn instance(&self, handle: &str) -> PluginResult<Arc<Instance>> {
        self.instances
            .lock()
            .unwrap()
            .get(handle)
            .cloned()
            .ok_or_else(|| PluginError::new(ErrorCode::InstanceNotLoaded, "音源实例未装载"))
    }

    async fn request(
        &self,
        handle: &str,
        track: &Track,
        action: SourceAction,
        quality: Option<lxsc_plugin_sdk::proto::Quality>,
    ) -> PluginResult<Value> {
        let instance = self.instance(handle)?;
        let cap = instance
            .capabilities
            .get(&track.platform)
            .ok_or_else(|| PluginError::new(ErrorCode::NotFound, "音源不支持曲目所属平台"))?;
        if !cap.actions.contains(&action) {
            return Err(PluginError::new(ErrorCode::Unsupported, "音源未声明该动作"));
        }
        let mut info = json!({"musicInfo": model::music_info(track)?});
        if let Some(quality) = quality {
            let wire = cap
                .names
                .get(&quality)
                .ok_or_else(|| PluginError::new(ErrorCode::NoQuality, "音源未声明所请求的音质"))?;
            info["type"] = Value::String(wire.clone());
        }
        let action_name = match action {
            SourceAction::MusicUrl => "musicUrl",
            SourceAction::Lyric => "lyric",
            SourceAction::Pic => "pic",
        };
        let timeout = if action == SourceAction::MusicUrl {
            self.timing.music
        } else {
            self.timing.media
        };
        // SDK 在断连、截止时间和卸载时丢弃这个 future；Environment 的 Drop 取消守卫继续传导到 JS。
        instance
            .environment
            .call(
                "__lx_request",
                vec![json!({"source":track.platform,"action":action_name,"info":info})],
                CallOptions::with_timeout(timeout),
            )
            .await
            .map_err(map_error)
    }
}

#[async_trait]
impl SourcePlugin for LxSource {
    async fn load(
        &self,
        ctx: &PluginContext,
        handle: &str,
        request: LoadInstanceRequest,
    ) -> PluginResult<LoadInstanceResponse> {
        self.configure(ctx);
        self.load_content(
            handle,
            request,
            ctx.http().into(),
            Self::callbacks(ctx, handle),
        )
        .await
    }

    async fn unload(&self, _ctx: &PluginContext, handle: &str) -> PluginResult<()> {
        let operation = self.operation(handle);
        let _guard = operation.lock().await;
        self.remove(handle).await
    }

    async fn music_url(
        &self,
        ctx: &PluginContext,
        handle: &str,
        request: MusicUrlRequest,
    ) -> PluginResult<MusicUrlResponse> {
        self.configure(ctx);
        let output = self
            .request(
                handle,
                &request.track,
                SourceAction::MusicUrl,
                Some(request.quality),
            )
            .await?;
        music_url(output)
    }

    async fn lyric(
        &self,
        ctx: &PluginContext,
        handle: &str,
        request: TrackMediaRequest,
    ) -> PluginResult<Lyrics> {
        self.configure(ctx);
        let value = self
            .request(handle, &request.track, SourceAction::Lyric, None)
            .await?;
        lyric(value)
    }

    async fn pic(
        &self,
        ctx: &PluginContext,
        handle: &str,
        request: TrackMediaRequest,
    ) -> PluginResult<PicResponse> {
        self.configure(ctx);
        let value = self
            .request(handle, &request.track, SourceAction::Pic, None)
            .await?;
        pic(value)
    }
}

fn music_url(output: Value) -> PluginResult<MusicUrlResponse> {
    let url = output
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(invalid_response)?
        .to_owned();
    validate_url(&url)?;
    // __lx_request 的 type 是原始请求类型，不是脚本探测到的实际音质；不能据此宣称降档。
    Ok(MusicUrlResponse { url, quality: None })
}

fn lyric(value: Value) -> PluginResult<Lyrics> {
    let output: Lyrics = serde_json::from_value(value).map_err(|_| invalid_response())?;
    if output.lyric.trim().is_empty()
        && output
            .lxlyric
            .as_deref()
            .is_none_or(|v| v.trim().is_empty())
    {
        return Err(invalid_response());
    }
    output.validate().map_err(|_| invalid_response())?;
    Ok(output)
}

fn pic(value: Value) -> PluginResult<PicResponse> {
    let url = value.as_str().ok_or_else(invalid_response)?.to_owned();
    validate_url(&url)?;
    Ok(PicResponse { url })
}

fn validate_url(url: &str) -> PluginResult<()> {
    MusicUrlResponse {
        url: url.into(),
        quality: None,
    }
    .validate()
    .map_err(|_| invalid_response())?;
    if !url::Url::parse(url).is_ok_and(|v| {
        matches!(v.scheme(), "http" | "https") && v.has_host() && v.port() != Some(0)
    }) {
        return Err(invalid_response());
    }
    Ok(())
}

fn invalid_response() -> PluginError {
    PluginError::new(ErrorCode::InvalidResponse, "音源返回内容不符合插件协议")
}
fn load_failed(message: &str) -> PluginError {
    PluginError::new(ErrorCode::LoadFailed, message)
}

fn load_error(error: JsError) -> PluginError {
    match error {
        JsError::Timeout => load_failed("初始化超时，请确保脚本及时发送 inited"),
        JsError::Cancelled | JsError::Closed => load_failed("脚本装载已取消"),
        JsError::Exception(error) => load_failed(&format!(
            "脚本执行出错：{}",
            error.message.chars().take(2000).collect::<String>()
        )),
        other => load_failed(&format!("无法装载脚本：{other}")),
    }
}

fn map_error(error: JsError) -> PluginError {
    match error {
        JsError::Busy => PluginError::new(ErrorCode::Busy, "JS 调用额度已满"),
        JsError::Timeout => PluginError::new(ErrorCode::Timeout, "音源调用超过截止时间"),
        JsError::Cancelled | JsError::Closed => {
            PluginError::new(ErrorCode::InstanceNotLoaded, "实例调用已取消或环境已卸载")
        }
        JsError::Exception(error) => model::classify_error(error),
        _ => PluginError::new(ErrorCode::Upstream, "音源运行出错"),
    }
}

#[cfg(test)]
mod tests;
