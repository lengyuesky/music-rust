use std::{
    env,
    future::IntoFuture,
    io::{self, Read},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context as _, Result, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, FromRequest, FromRequestParts, Path, Request, State},
    http::{HeaderMap, StatusCode, header::AUTHORIZATION, request::Parts},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use lxsc_proto::{
    ConfigureRequest, ErrorCode, ErrorResponse, HandshakeResponse, NetworkConfig, PROTOCOL_VERSION,
    PluginError, PluginKind, Settings, header, path,
};
use serde::de::DeserializeOwned;
use subtle::ConstantTimeEq;
use tokio::{net::UnixListener, sync::watch, time::timeout};
use tokio_util::sync::CancellationToken;

use crate::{HostClient, OutboundClient, OutboundError, OutboundResponse};

pub type PluginResult<T> = Result<T, PluginError>;

struct Environment {
    id: String,
    socket: PathBuf,
    host_socket: PathBuf,
    token: String,
    protocol: u32,
    log_level: LogLevel,
}

impl Environment {
    fn read() -> Result<Self> {
        fn required(key: &str) -> Result<String> {
            let value = env::var(key).with_context(|| format!("缺少或无法读取 {key}"))?;
            ensure!(!value.is_empty(), "{key} 不能为空");
            Ok(value)
        }
        fn socket(key: &str) -> Result<PathBuf> {
            env::var_os(key)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .with_context(|| format!("缺少 {key}"))
        }
        let protocol = required("LXSC_PROTOCOL")?.parse()?;
        ensure!(
            protocol == PROTOCOL_VERSION,
            "不支持宿主的协议版本 {protocol}"
        );
        let log_level = match required("LXSC_LOG_LEVEL")?.as_str() {
            "error" => LogLevel::Error,
            "warn" => LogLevel::Warn,
            "info" => LogLevel::Info,
            "debug" => LogLevel::Debug,
            _ => anyhow::bail!("LXSC_LOG_LEVEL 不合法"),
        };
        Ok(Self {
            id: required("LXSC_PLUGIN_ID")?,
            socket: socket("LXSC_PLUGIN_SOCKET")?,
            host_socket: socket("LXSC_HOST_SOCKET")?,
            token: required("LXSC_PLUGIN_TOKEN")?,
            protocol,
            log_level,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
}

impl LogLevel {
    fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
        }
    }
}

struct Snapshot {
    settings: Arc<Settings>,
    http: OutboundClient,
}

/// 即使长期持有这个句柄，每次发起请求也会读取最新出站配置。
#[derive(Clone)]
pub struct PluginHttp(watch::Receiver<Arc<Snapshot>>);

impl PluginHttp {
    pub async fn execute(
        &self,
        request: reqwest::Request,
    ) -> Result<OutboundResponse, OutboundError> {
        self.execute_with_options(request, crate::OutboundRequestOptions::default())
            .await
    }

    pub async fn execute_with_options(
        &self,
        request: reqwest::Request,
        options: crate::OutboundRequestOptions,
    ) -> Result<OutboundResponse, OutboundError> {
        let client = self.0.borrow().http.clone();
        client.execute_with_options(request, options).await
    }

    pub async fn execute_detailed(
        &self,
        request: reqwest::Request,
        options: crate::OutboundRequestOptions,
    ) -> Result<crate::OutboundDetails, OutboundError> {
        let client = self.0.borrow().http.clone();
        client.execute_detailed(request, options).await
    }
}

pub struct SettingsSubscription(watch::Receiver<Arc<Snapshot>>);

impl SettingsSubscription {
    /// 返回当前设置并将它标记为已读。
    pub fn current(&mut self) -> Arc<Settings> {
        self.0.borrow_and_update().settings.clone()
    }

    /// 等待新配置；更新较快时只返回最新快照。
    pub async fn changed(&mut self) -> Result<Arc<Settings>, watch::error::RecvError> {
        self.0.changed().await?;
        Ok(self.current())
    }
}

#[derive(Clone)]
pub struct PluginContext {
    identity: Arc<HandshakeResponse>,
    host: HostClient,
    configuration: watch::Receiver<Arc<Snapshot>>,
    log_level: LogLevel,
}

impl PluginContext {
    pub fn identity(&self) -> &HandshakeResponse {
        &self.identity
    }

    pub fn host(&self) -> &HostClient {
        &self.host
    }

    pub fn settings(&self) -> Arc<Settings> {
        self.configuration.borrow().settings.clone()
    }

    pub fn subscribe_settings(&self) -> SettingsSubscription {
        SettingsSubscription(self.configuration.clone())
    }

    pub fn http(&self) -> PluginHttp {
        PluginHttp(self.configuration.clone())
    }

    pub fn log(&self, level: LogLevel, message: impl AsRef<str>) {
        if level <= self.log_level {
            write_log(level, message.as_ref());
        }
    }
}

fn write_log(level: LogLevel, message: &str) {
    eprintln!(
        "{}",
        serde_json::json!({"level": level.as_str(), "msg": message})
    );
}

#[derive(Clone)]
struct Control {
    identity: Arc<HandshakeResponse>,
    update: watch::Sender<Arc<Snapshot>>,
    token: Arc<str>,
    shutdown: CancellationToken,
}

pub(crate) async fn run(
    version: &str,
    kind: PluginKind,
    build: impl FnOnce(PluginContext) -> PluginRoutes,
) -> Result<()> {
    let env = Environment::read()?;
    let identity = Arc::new(HandshakeResponse {
        protocol: env.protocol,
        id: env.id,
        version: version.into(),
        kind,
    });
    let shutdown = CancellationToken::new();
    let (update, configuration) = watch::channel(Arc::new(Snapshot {
        settings: Arc::default(),
        http: OutboundClient::new(&NetworkConfig::default())?,
    }));
    let ctx = PluginContext {
        identity: identity.clone(),
        host: HostClient::new(&env.host_socket, &env.token)?,
        configuration,
        log_level: env.log_level,
    };
    let control = Control {
        identity,
        update,
        token: env.token.into(),
        shutdown: shutdown.clone(),
    };
    // 插件作者的路由构造函数也可能做初始化；在调用它以前先监视宿主存活。
    monitor_stdin()?;
    let routes = build(ctx);
    let app = control_router(control, routes);
    let listener = UnixListener::bind(&env.socket).context("无法监听插件套接字")?;
    let _socket = OwnedSocket(env.socket.clone());
    tokio::fs::set_permissions(&env.socket, std::fs::Permissions::from_mode(0o600)).await?;
    let serve = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown.clone().cancelled_owned())
        .into_future();
    tokio::pin!(serve);
    tokio::select! {
        result = &mut serve => result?,
        () = shutdown.cancelled() => {
            if let Ok(result) = timeout(Duration::from_secs(2), &mut serve).await {
                result?;
            }
        }
    }
    Ok(())
}

fn monitor_stdin() -> io::Result<()> {
    std::thread::Builder::new()
        .name("lxsc-stdin".into())
        .spawn(|| {
            let mut stdin = io::stdin().lock();
            let mut buf = [0; 128];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) => std::process::exit(0),
                    Ok(_) => (),
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => (),
                    Err(error) => {
                        write_log(LogLevel::Error, &format!("无法监视宿主管道：{error}"));
                        std::process::exit(1);
                    }
                }
            }
        })?;
    Ok(())
}

struct OwnedSocket(PathBuf);

impl Drop for OwnedSocket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub(crate) enum PluginRoutes {
    Typed(Router),
    Service(Router),
}

fn control_router(control: Control, routes: PluginRoutes) -> Router {
    let api = Router::new()
        .route(path::HANDSHAKE, get(handshake))
        .route(path::CONFIGURE, post(configure))
        .route(path::HEALTH, get(|| async { StatusCode::NO_CONTENT }))
        .route(path::SHUTDOWN, post(shutdown))
        .with_state(control.clone());
    let (api, service) = match routes {
        PluginRoutes::Typed(routes) => (api.merge(routes), None),
        PluginRoutes::Service(service) => (api, Some(service)),
    };
    let api = api
        .fallback(unsupported)
        .method_not_allowed_fallback(bad_method)
        // 来自主机的实例数据可以超过 axum 默认的 2 MiB。
        .layer(DefaultBodyLimit::disable())
        .layer(middleware::from_fn_with_state(control.clone(), guard_api));
    match service {
        None => api,
        Some(service) => crate::service::dispatch(api, service, control.token),
    }
}

async fn handshake(State(control): State<Control>) -> Json<HandshakeResponse> {
    Json((*control.identity).clone())
}

async fn configure(
    State(control): State<Control>,
    ApiJson(request): ApiJson<ConfigureRequest>,
) -> WireResult<StatusCode> {
    let http = control
        .update
        .borrow()
        .http
        .reconfigure(&request.network)
        .map_err(|_| WireError::new(ErrorCode::BadRequest, "出站网络配置无效"))?;
    control.update.send_replace(Arc::new(Snapshot {
        settings: Arc::new(request.settings),
        http,
    }));
    Ok(StatusCode::NO_CONTENT)
}

async fn shutdown(State(control): State<Control>) -> StatusCode {
    control.shutdown.cancel();
    StatusCode::NO_CONTENT
}

async fn unsupported() -> WireError {
    WireError::new(ErrorCode::Unsupported, "不提供此接口")
}

async fn bad_method() -> WireError {
    WireError::new(ErrorCode::BadRequest, "请求方法不匹配")
}

async fn guard_api(State(control): State<Control>, request: Request, next: Next) -> Response {
    let allowed = unique_header(request.headers(), AUTHORIZATION.as_str())
        .and_then(|value| value.split_once(' '))
        .is_some_and(|(scheme, token)| {
            scheme.eq_ignore_ascii_case("bearer") && matches_token(token, &control.token)
        });
    if !allowed {
        return WireError::unauthorized().into_response();
    }
    let futures = |request| next.run(request);
    if !request.headers().contains_key(header::DEADLINE_MS) {
        return futures(request).await;
    }
    let Some(ms) = unique_header(request.headers(), header::DEADLINE_MS)
        .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|value| value.parse::<u64>().ok())
    else {
        return WireError::new(ErrorCode::BadRequest, "截止时间头不合法").into_response();
    };
    if ms != 0
        && let Ok(response) = timeout(Duration::from_millis(ms), futures(request)).await
    {
        return response;
    }
    WireError::new(ErrorCode::Timeout, "超过截止时间").into_response()
}

pub(crate) fn matches_token(actual: &str, expected: &str) -> bool {
    bool::from(actual.as_bytes().ct_eq(expected.as_bytes()))
}

pub(crate) fn unique_header<'a>(headers: &'a HeaderMap, key: &str) -> Option<&'a str> {
    let mut values = headers.get_all(key).iter();
    let first = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(first)
}

pub(crate) struct ApiPath(pub String);

impl<S: Send + Sync> FromRequestParts<S> for ApiPath {
    type Rejection = WireError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        Path::<String>::from_request_parts(parts, state)
            .await
            .map(|Path(value)| Self(value))
            .map_err(|_| WireError::new(ErrorCode::BadRequest, "路径参数不合法"))
    }
}

pub(crate) struct ApiJson<T>(pub T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for ApiJson<T> {
    type Rejection = WireError;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        // serde 的拒绝详情可能包含密钥等原始数据，不写进错误响应。
        Json::<T>::from_request(request, state)
            .await
            .map(|Json(value)| Self(value))
            .map_err(|_| WireError::new(ErrorCode::BadRequest, "JSON 请求体不合法"))
    }
}

pub(crate) struct WireError(pub PluginError);
pub(crate) type WireResult<T> = Result<T, WireError>;

impl WireError {
    pub(crate) fn new(code: ErrorCode, message: &str) -> Self {
        Self(PluginError::new(code, message))
    }

    pub(crate) fn unauthorized() -> Self {
        Self::new(ErrorCode::Unauthorized, "令牌错误")
    }
}

impl From<PluginError> for WireError {
    fn from(error: PluginError) -> Self {
        Self(error)
    }
}

impl IntoResponse for WireError {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.0.code.http_status())
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (status, Json(ErrorResponse { error: self.0 })).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use tokio::{
        io::AsyncWriteExt as _,
        net::{TcpListener, UnixStream},
        sync::mpsc,
    };
    use tower::ServiceExt as _;

    fn control() -> (Control, watch::Receiver<Arc<Snapshot>>) {
        let (update, receiver) = watch::channel(Arc::new(Snapshot {
            settings: Arc::default(),
            http: OutboundClient::new(&NetworkConfig::default()).unwrap(),
        }));
        (
            Control {
                identity: Arc::new(HandshakeResponse {
                    protocol: PROTOCOL_VERSION,
                    id: "test-plugin".into(),
                    version: "0.1.0".into(),
                    kind: PluginKind::Source,
                }),
                update,
                token: "test-token".into(),
                shutdown: CancellationToken::new(),
            },
            receiver,
        )
    }

    #[tokio::test]
    async fn 连接断开会取消未完成的调用() {
        struct OnDrop(mpsc::UnboundedSender<&'static str>);
        impl Drop for OnDrop {
            fn drop(&mut self) {
                let _ = self.0.send("取消");
            }
        }
        let (control, _) = control();
        let (signal, mut signals) = mpsc::unbounded_channel();
        let routes = Router::new().route(
            "/v1/slow",
            get(move || async move {
                let _guard = OnDrop(signal.clone());
                signal.send("开始").unwrap();
                std::future::pending::<StatusCode>().await
            }),
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plugin.sock");
        let server = UnixListener::bind(&path).unwrap();
        let task = tokio::spawn(async move {
            axum::serve(server, control_router(control, PluginRoutes::Typed(routes))).await
        });
        let mut stream = UnixStream::connect(&path).await.unwrap();
        stream.write_all(b"GET /v1/slow HTTP/1.1\r\nHost: socket.invalid\r\nAuthorization: Bearer test-token\r\n\r\n").await.unwrap();
        assert_eq!(
            timeout(Duration::from_secs(2), signals.recv())
                .await
                .unwrap(),
            Some("开始")
        );
        drop(stream);
        assert_eq!(
            timeout(Duration::from_secs(2), signals.recv())
                .await
                .unwrap(),
            Some("取消")
        );
        task.abort();
    }

    #[tokio::test]
    async fn 截止时间和鉴权返回协议错误() {
        let (control, _) = control();
        let routes = Router::new().route("/v1/slow", get(std::future::pending::<StatusCode>));
        let app = control_router(control, PluginRoutes::Typed(routes));
        let mut request = Request::builder()
            .uri("/v1/slow")
            .header(header::DEADLINE_MS, "1");
        let response = app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        request = Request::builder()
            .uri("/v1/slow")
            .header(header::DEADLINE_MS, "1");
        let response = app
            .oneshot(
                request
                    .header(AUTHORIZATION, "Bearer test-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<ErrorResponse>(&body)
                .unwrap()
                .error
                .code,
            ErrorCode::Timeout
        );
    }

    #[tokio::test]
    async fn 已持有的出站句柄和订阅都看见新配置() {
        let (control, receiver) = control();
        let http = PluginHttp(receiver.clone());
        let mut settings = SettingsSubscription(receiver);
        assert!(settings.current().is_empty());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let request = reqwest::Request::new(
            reqwest::Method::GET,
            format!("http://{}/", listener.local_addr().unwrap())
                .parse()
                .unwrap(),
        );
        assert!(matches!(
            http.execute(request.try_clone().unwrap()).await,
            Err(OutboundError::PrivateAddress)
        ));
        let local = tokio::spawn(async move {
            axum::serve(listener, Router::new().route("/", get(|| async { "好" }))).await
        });
        let app = control_router(control, PluginRoutes::Typed(Router::new()));
        let snapshot = ConfigureRequest {
            settings: Settings::from_iter([("example".to_owned(), "测试".into())]),
            network: NetworkConfig {
                allow_private: true,
                ..NetworkConfig::default()
            },
        };
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(path::CONFIGURE)
                    .header(AUTHORIZATION, "Bearer test-token")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&snapshot).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert_eq!(*settings.changed().await.unwrap(), snapshot.settings);
        assert_eq!(http.execute(request).await.unwrap().body, "好".as_bytes());
        local.abort();
    }
}
