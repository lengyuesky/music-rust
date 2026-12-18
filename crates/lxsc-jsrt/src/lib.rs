//! 与宿主解耦的 QuickJS 环境。每个环境只有一个专属线程、一个 runtime 和一个 context。
//!
//! `Environment` 是 `Send + Sync`；JS 值从不离开专属线程，跨线程只传 JSON。
//! 每次宏任务及其全部 Promise jobs 共用一次调用的归属。定时器与 fetch 在登记时继承归属；
//! 调用结束、超时、取消或环境关闭都会取消它们，迟到事件不再进入 JS。
//!
//! 归属的一个有意限制：两个并发调用若共享同一个进行中的 Promise，等待方续体属于完成方。
//! 完成方结束后，等待方由该续体派生的定时器/fetch 也会被取消，等待方可能最终超时。
//! 对彼此独立的 Promise、定时器和 HTTP 调用则没有这个限制。
//!
//! 初始化用 `load_scripts`：按顺序求值，期间派生任务属于同一次有截止时间的初始化；
//! 成功后它们成为环境级后台任务，失败时全部取消。普通 `call` 不保留后台任务。
//! HTTP 在创建环境时的 Tokio 运行时执行，不受 JS 线程的 CPU 占用影响；应先关闭环境，
//! 再关闭该 Tokio 运行时。

mod codec;
mod fetch;
mod gate;
mod globals;
mod worker;

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

pub use gate::{CallGate, GateConfig, GateSnapshot};
use lxsc_plugin_sdk::{OutboundClient, PluginHttp};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
pub use tokio_util::sync::CancellationToken;

/// 可跨线程保存的日志接收器，实际回调始终在 JS 专属线程执行。
pub type LogCallback = Arc<dyn Fn(&str, &str) + Send + Sync>;
/// inited/updateAlert 的原始 JSON 字符串接收器。
pub type EventCallback = Arc<dyn Fn(&str) + Send + Sync>;

/// 日志与事件回调在环境的专属线程上执行，必须快速返回，不要同步重入环境。
#[derive(Clone, Default)]
pub struct Callbacks {
    pub log: Option<LogCallback>,
    /// 收到与 Go 桥相同的 JSON 字符串，不在桥中解读脚本的能力声明。
    pub inited: Option<EventCallback>,
    pub update_alert: Option<EventCallback>,
}

#[derive(Clone)]
pub struct RuntimeOptions {
    pub name: String,
    pub memory_limit: usize,
    pub stack_limit: usize,
    /// 桥接二进制输入和解压结果的上限；fetch 还受 SDK 实际使用的配置快照约束。
    pub max_body_bytes: usize,
    /// 限制保存在 Rust 侧的定时器和待交付 HTTP 回调，避免绕过 JS 内存限制。
    pub max_pending_resources: usize,
    /// 同一进程的环境应共用一个闸。默认就是进程级的共享闸。
    pub gate: CallGate,
}

impl Default for RuntimeOptions {
    fn default() -> Self {
        Self {
            name: "lxsc-js".into(),
            memory_limit: 64 * 1024 * 1024,
            stack_limit: 512 * 1024,
            max_body_bytes: 64 * 1024 * 1024,
            max_pending_resources: 4096,
            gate: CallGate::global(),
        }
    }
}

#[derive(Clone)]
pub struct CallOptions {
    /// 截止时间包括并发排队，不会因 JS 已经开始而续期。
    pub deadline: Instant,
    pub cancellation: CancellationToken,
}

impl CallOptions {
    pub fn with_timeout(timeout: Duration) -> Self {
        let now = Instant::now();
        Self {
            deadline: now.checked_add(timeout).unwrap_or(now),
            cancellation: CancellationToken::new(),
        }
    }

    pub(crate) fn check(&self) -> Result<(), JsError> {
        if self.cancellation.is_cancelled() {
            Err(JsError::Cancelled)
        } else if Instant::now() >= self.deadline {
            Err(JsError::Timeout)
        } else {
            Ok(())
        }
    }
}

impl Default for CallOptions {
    fn default() -> Self {
        Self::with_timeout(Duration::from_secs(20))
    }
}

#[derive(Clone)]
pub struct Script {
    pub name: String,
    pub source: Arc<str>,
}

impl Script {
    pub fn new(name: impl Into<String>, source: impl Into<Arc<str>>) -> Self {
        Self {
            name: name.into(),
            source: source.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct JsException {
    pub message: String,
    pub code: Option<String>,
    /// 脚本的 retryAfter 原值，单位秒；错误分类和钳制交给插件。
    pub retry_after: Option<i64>,
    pub stack: Option<String>,
}

#[derive(Clone, Debug, thiserror::Error, PartialEq)]
pub enum JsError {
    #[error("JS 调用繁忙，执行与排队额度已满")]
    Busy,
    #[error("JS 调用超过截止时间")]
    Timeout,
    #[error("JS 调用已取消")]
    Cancelled,
    #[error("JS 环境已关闭")]
    Closed,
    #[error("无效的 JS 运行配置：{0}")]
    InvalidOptions(String),
    #[error("JS 引擎错误：{0}")]
    Engine(String),
    #[error("JS 脚本异常：{0:?}")]
    Exception(JsException),
}

/// 两种客户端都使用 SDK 的受限出站实现；插件应传入 `ctx.http()` 以响应热配置。
#[derive(Clone)]
pub enum HttpClient {
    Plugin(PluginHttp),
    Standalone(OutboundClient),
}

impl From<PluginHttp> for HttpClient {
    fn from(value: PluginHttp) -> Self {
        Self::Plugin(value)
    }
}

impl From<OutboundClient> for HttpClient {
    fn from(value: OutboundClient) -> Self {
        Self::Standalone(value)
    }
}

#[derive(Clone)]
pub struct Environment(Arc<EnvironmentInner>);

struct EnvironmentInner {
    sender: mpsc::UnboundedSender<worker::Command>,
    lifetime: CancellationToken,
    thread: Mutex<Option<JoinHandle<()>>>,
    next_id: AtomicU64,
    gate: CallGate,
}

impl Drop for EnvironmentInner {
    fn drop(&mut self) {
        self.lifetime.cancel();
        let _ = self.sender.send(worker::Command::Wake);
        if let Some(thread) = self.thread.get_mut().unwrap().take() {
            let _ = thread.join();
        }
    }
}

impl Environment {
    pub async fn new(
        http: impl Into<HttpClient>,
        options: RuntimeOptions,
        callbacks: Callbacks,
    ) -> Result<Self, JsError> {
        if options.memory_limit == 0
            || options.stack_limit == 0
            || options.max_body_bytes == 0
            || options.max_pending_resources == 0
        {
            return Err(JsError::InvalidOptions("资源上限必须大于零".into()));
        }
        let network = tokio::runtime::Handle::try_current()
            .map_err(|_| JsError::InvalidOptions("创建 JS 环境需要 Tokio 运行时".into()))?;
        let (sender, receiver) = mpsc::unbounded_channel();
        let (ready, started) = oneshot::channel();
        let lifetime = CancellationToken::new();
        let thread_lifetime = lifetime.clone();
        let gate = options.gate.clone();
        let http = http.into();
        let thread = std::thread::Builder::new()
            .name(options.name.clone())
            .stack_size(options.stack_limit.saturating_mul(4).max(2 * 1024 * 1024))
            .spawn(move || {
                worker::run(
                    http,
                    options,
                    callbacks,
                    thread_lifetime,
                    network,
                    receiver,
                    ready,
                )
            })
            .map_err(|e| JsError::Engine(format!("无法启动 JS 线程：{e}")))?;
        let environment = Self(Arc::new(EnvironmentInner {
            sender,
            lifetime,
            thread: Mutex::new(Some(thread)),
            next_id: AtomicU64::new(1),
            gate,
        }));
        started.await.map_err(|_| JsError::Closed)??;
        Ok(environment)
    }

    /// 顺序求值脚本；成功时保留初始化的后台任务。可选择等最多指定时长的 inited 事件。
    /// `wait_for_inited` 从最后一段脚本求值完毕后计时，且不会超过整体截止时间。
    pub async fn load_scripts(
        &self,
        scripts: Vec<Script>,
        options: CallOptions,
        wait_for_inited: Option<Duration>,
    ) -> Result<Option<Value>, JsError> {
        let value = self
            .request(
                worker::Operation::Initialize {
                    scripts,
                    wait_for_inited,
                },
                options,
            )
            .await?;
        Ok((!value.is_null()).then_some(value))
    }

    pub async fn evaluate(
        &self,
        name: impl Into<String>,
        source: impl Into<Arc<str>>,
        options: CallOptions,
    ) -> Result<(), JsError> {
        self.load_scripts(vec![Script::new(name, source)], options, None)
            .await
            .map(|_| ())
    }

    /// 调用一个全局函数（例如 `__lx_request` 或 `__sdk_call`），等待普通返回值或 Promise。
    /// 参数是独立的 JSON 值；undefined 结果归一为 JSON null。
    pub async fn call(
        &self,
        function: impl Into<String>,
        args: Vec<Value>,
        options: CallOptions,
    ) -> Result<Value, JsError> {
        self.request(
            worker::Operation::Call {
                function: function.into(),
                args,
            },
            options,
        )
        .await
    }

    async fn request(
        &self,
        operation: worker::Operation,
        options: CallOptions,
    ) -> Result<Value, JsError> {
        options.check()?;
        if self.0.lifetime.is_cancelled() {
            return Err(JsError::Closed);
        }
        let permit = tokio::select! {
            biased;
            () = self.0.lifetime.cancelled() => return Err(JsError::Closed),
            permit = self.0.gate.enter(&options) => permit?,
        };
        let id = self.0.next_id.fetch_add(1, Ordering::Relaxed);
        let scope = Arc::new(worker::Scope::new(id, options.deadline));
        let mut guard = worker::CancelGuard::new(scope.clone(), self.0.sender.clone());
        let (reply, result) = oneshot::channel();
        self.0
            .sender
            .send(worker::Command::Request(worker::Request {
                operation,
                scope,
                reply,
                permit,
            }))
            .map_err(|_| JsError::Closed)?;
        let outcome = tokio::select! {
            biased;
            () = self.0.lifetime.cancelled() => Err(JsError::Closed),
            () = options.cancellation.cancelled() => Err(JsError::Cancelled),
            () = tokio::time::sleep_until(options.deadline.into()) => Err(JsError::Timeout),
            result = result => result.unwrap_or(Err(JsError::Closed)),
        };
        if outcome.is_ok() || matches!(outcome, Err(JsError::Exception(_) | JsError::Engine(_))) {
            guard.disarm();
        }
        outcome
    }

    /// 立即发出环境级取消；即使仍有句柄克隆，后续调用也会得到 Closed。
    pub fn cancel(&self) {
        self.0.lifetime.cancel();
        let _ = self.0.sender.send(worker::Command::Wake);
    }

    /// 等待专属线程退出；同时取消所有调用、定时器及 HTTP。
    pub async fn close(&self) -> Result<(), JsError> {
        self.cancel();
        let thread = self.0.thread.lock().unwrap().take();
        if let Some(thread) = thread {
            tokio::task::spawn_blocking(move || thread.join())
                .await
                .map_err(|e| JsError::Engine(e.to_string()))?
                .map_err(|_| JsError::Engine("JS 线程异常退出".into()))?;
        }
        Ok(())
    }
}
