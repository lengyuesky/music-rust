//! 转发服务请求并管理流式正文与空闲超时。

use super::*;

use super::context::{
    ActiveRequest, DeliveryKind, client_address, delivery_directive, origin_host, plugin_uri,
    remove_hop_by_hop, remove_private_headers,
};

#[derive(Clone)]
pub(super) struct Proxy {
    pub(super) state: AppState,
    pub(super) trusted_proxies: Arc<[IpNet]>,
    pub(super) limits: Limits,
}
impl Proxy {
    pub(super) fn new(state: AppState) -> Self {
        let trusted_proxies = if state.config.trust_proxy {
            state.config.trusted_proxies.clone().into()
        } else {
            Arc::from([])
        };
        Self {
            state,
            trusted_proxies,
            limits: LIMITS,
        }
    }

    pub(super) async fn forward(
        &self,
        request: Request,
        peer: SocketAddr,
        plugin_id: &str,
        mount: &str,
        endpoint: &PluginEndpoint,
    ) -> Response {
        if request.method() == Method::CONNECT {
            return StatusCode::METHOD_NOT_ALLOWED.into_response();
        }
        let (mut parts, body) = request.into_parts();
        let declared_size = parts
            .headers
            .get(h::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok());
        if body.size_hint().lower() > self.limits.request_bytes
            || declared_size.is_some_and(|size| size > self.limits.request_bytes)
        {
            return StatusCode::PAYLOAD_TOO_LARGE.into_response();
        }
        let Ok(uri) = plugin_uri(&parts.uri, mount) else {
            return (StatusCode::BAD_REQUEST, "请求路径无效").into_response();
        };
        let original_headers = parts.headers.clone();
        remove_hop_by_hop(&mut parts.headers);
        let Some(host) = origin_host(&parts.headers, &parts.uri) else {
            return (StatusCode::BAD_REQUEST, "请求的 Host 无效").into_response();
        };
        // 当前直接监听 TCP，不从客户端请求的 URI scheme 推断 TLS。
        let (client_ip, secure) =
            client_address(peer.ip(), &original_headers, &self.trusted_proxies);
        let active = self.state.requests.register(
            plugin_id,
            parts.method.clone(),
            original_headers,
            client_ip,
            secure,
        );
        let context = &active.context;
        remove_private_headers(&mut parts.headers, true);
        parts.headers.insert(h::HOST, host.clone());
        let scheme = if secure { "https" } else { "http" };
        let internal = [
            (p::TOKEN, endpoint.token.clone()),
            (p::REQUEST_ID, context.id.clone()),
            (p::MOUNT, mount.into()),
            (p::CLIENT_IP, client_ip.to_string()),
            (p::SECURE, if secure { "1" } else { "0" }.into()),
            (
                p::ORIGIN,
                format!("{scheme}://{}", host.to_str().expect("已验证 Host")),
            ),
        ];
        for (name, value) in internal {
            let mut value = HeaderValue::from_str(&value).expect("由宿主生成的元数据头有效");
            value.set_sensitive(name == p::TOKEN);
            parts.headers.insert(name, value);
        }
        // Hyper 默认不为未知长度的 GET/HEAD 请求正文添加分块编码；重新分帧而非转发原头。
        if matches!(parts.method, Method::GET | Method::HEAD)
            && !body.is_end_stream()
            && body.size_hint().exact().is_none()
            && !parts.headers.contains_key(h::CONTENT_LENGTH)
        {
            parts
                .headers
                .insert(h::TRANSFER_ENCODING, HeaderValue::from_static("chunked"));
        }
        parts.uri = uri;
        parts.version = Version::HTTP_11;
        parts.extensions.clear();
        let upload_state = Arc::new(AtomicU8::new(0));
        let mut outbound = ForwardBody::new(body, self.limits.idle);
        outbound.upload = Some(Upload {
            remaining: self.limits.request_bytes,
            state: upload_state.clone(),
        });
        let request = Request::from_parts(parts, outbound);
        let exchange = timeout(
            self.limits.response_headers,
            self.exchange(endpoint, request),
        )
        .await;
        // 如果尚未向客户端输出响应头，可以明确区分上传限制和插件连接失败。
        match upload_state.load(Ordering::Relaxed) {
            UPLOAD_TOO_LARGE => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
            UPLOAD_IDLE => return StatusCode::REQUEST_TIMEOUT.into_response(),
            _ => {}
        }
        let (response, connection) = match exchange {
            Ok(Ok(exchange)) => exchange,
            Ok(Err(error)) => {
                tracing::debug!(plugin_id, request_id = %context.id, %error, "服务插件代理连接失败");
                return (StatusCode::BAD_GATEWAY, "服务插件连接失败").into_response();
            }
            Err(_) => {
                return (StatusCode::GATEWAY_TIMEOUT, "等待服务插件响应头超时").into_response();
            }
        };
        let (mut parts, body) = response.into_parts();
        if parts.status.is_informational() {
            return (StatusCode::BAD_GATEWAY, "服务插件不能升级连接").into_response();
        }
        remove_hop_by_hop(&mut parts.headers);
        match delivery_directive(parts.status, &parts.headers) {
            Ok(Some(directive)) => {
                // 插件的响应正文不是媒体数据，不读取也不转发，并立即断开插件连接。
                drop(body);
                drop(connection);
                let delivery = DeliveryRequest {
                    ticket: directive.ticket,
                    client_request: active.context.clone(),
                    disposition: directive.disposition,
                };
                let response = match directive.kind {
                    DeliveryKind::Audio => media::deliver_audio(&self.state, delivery).await,
                    DeliveryKind::Cover => media::deliver_cover(&self.state, delivery).await,
                };
                let (parts, body) = response.into_parts();
                Response::from_parts(parts, self.response_body(body, active, None))
            }
            Ok(None) => {
                remove_private_headers(&mut parts.headers, false);
                Response::from_parts(parts, self.response_body(body, active, Some(connection)))
            }
            Err(()) => (StatusCode::BAD_GATEWAY, "服务插件的交付指令无效").into_response(),
        }
    }

    async fn exchange(
        &self,
        endpoint: &PluginEndpoint,
        request: Request<ForwardBody<Body>>,
    ) -> anyhow::Result<(Response<Incoming>, ConnectionTask)> {
        let stream = UnixStream::connect(&endpoint.socket).await?;
        let (mut sender, connection) =
            http1::handshake(TokioIo::new(WriteIdle::new(stream, self.limits.idle))).await?;
        let connection = ConnectionTask(tokio::spawn(async move {
            let _ = connection.await;
        }));
        let response = sender.send_request(request).await?;
        Ok((response, connection))
    }

    fn response_body<B>(
        &self,
        body: B,
        request: ActiveRequest,
        connection: Option<ConnectionTask>,
    ) -> Body
    where
        B: HttpBody<Data = Bytes> + Send + Unpin + 'static,
        B::Error: Into<axum::BoxError>,
    {
        let mut body = ForwardBody::new(body, self.limits.idle);
        body.lifetime = Some(ResponseLifetime {
            _request: request,
            _connection: connection,
        });
        Body::new(body)
    }
}

pub(super) struct ConnectionTask(pub(super) JoinHandle<()>);

impl Drop for ConnectionTask {
    fn drop(&mut self) {
        // JoinHandle 默认分离后台任务；这里超时或取消一定要关掉 UDS。
        self.0.abort();
    }
}

struct ResponseLifetime {
    _request: ActiveRequest,
    _connection: Option<ConnectionTask>,
}

const UPLOAD_TOO_LARGE: u8 = 1;
const UPLOAD_IDLE: u8 = 2;

struct Upload {
    remaining: u64,
    state: Arc<AtomicU8>,
}

pub(super) struct ForwardBody<B> {
    inner: B,
    read: IdleTimer,
    upload: Option<Upload>,
    lifetime: Option<ResponseLifetime>,
    done: bool,
}

impl<B> ForwardBody<B> {
    pub(super) fn new(inner: B, idle: Duration) -> Self {
        Self {
            inner,
            read: IdleTimer::new(idle),
            upload: None,
            lifetime: None,
            done: false,
        }
    }

    fn finish(&mut self) {
        self.done = true;
        self.lifetime.take();
    }
}

impl<B> HttpBody for ForwardBody<B>
where
    B: HttpBody<Data = Bytes> + Unpin,
    B::Error: Into<axum::BoxError>,
{
    type Data = Bytes;
    type Error = axum::BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let this = self.get_mut();
        if this.done {
            return Poll::Ready(None);
        }
        loop {
            match Pin::new(&mut this.inner).poll_frame(cx) {
                Poll::Ready(Some(Ok(frame))) => {
                    // Trailer / TE 属逐跳约定，因此不转发尾字段（也不能夹带 X-Lxsc-*）。
                    let Some(data) = frame.data_ref() else {
                        continue;
                    };
                    if data.is_empty() {
                        continue;
                    }
                    if let Some(upload) = &mut this.upload {
                        let Some(left) = upload.remaining.checked_sub(data.len() as u64) else {
                            upload.state.store(UPLOAD_TOO_LARGE, Ordering::Relaxed);
                            this.finish();
                            return Poll::Ready(Some(Err(io::Error::other(
                                "客户端请求体超出上限",
                            )
                            .into())));
                        };
                        upload.remaining = left;
                    }
                    this.read.reset();
                    return Poll::Ready(Some(Ok(frame)));
                }
                Poll::Ready(Some(Err(error))) => {
                    this.finish();
                    return Poll::Ready(Some(Err(error.into())));
                }
                Poll::Ready(None) => {
                    this.finish();
                    return Poll::Ready(None);
                }
                Poll::Pending if this.read.expired(cx) => {
                    if let Some(upload) = &this.upload {
                        upload.state.store(UPLOAD_IDLE, Ordering::Relaxed);
                    }
                    this.finish();
                    return Poll::Ready(Some(Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "代理读取正文超时",
                    )
                    .into())));
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }

    fn size_hint(&self) -> SizeHint {
        if self.done {
            SizeHint::with_exact(0)
        } else {
            self.inner.size_hint()
        }
    }

    fn is_end_stream(&self) -> bool {
        self.done || self.inner.is_end_stream()
    }
}

struct IdleTimer {
    limit: Duration,
    sleep: Option<Pin<Box<Sleep>>>,
}

impl IdleTimer {
    fn new(limit: Duration) -> Self {
        Self { limit, sleep: None }
    }

    fn expired(&mut self, cx: &mut Context<'_>) -> bool {
        self.sleep
            .get_or_insert_with(|| Box::pin(sleep(self.limit)))
            .as_mut()
            .poll(cx)
            .is_ready()
    }

    fn reset(&mut self) {
        self.sleep = None;
    }
}

/// 正文按需轮询，写入反压由底层套接字计时（停止轮询正文不会掩盖写阻塞）。
pub(crate) struct WriteIdle<T> {
    inner: T,
    write: IdleTimer,
}

impl<T> WriteIdle<T> {
    pub(super) fn new(inner: T, idle: Duration) -> Self {
        Self {
            inner,
            write: IdleTimer::new(idle),
        }
    }

    fn poll_write_with<R>(
        &mut self,
        cx: &mut Context<'_>,
        op: impl FnOnce(Pin<&mut T>, &mut Context<'_>) -> Poll<io::Result<R>>,
    ) -> Poll<io::Result<R>>
    where
        T: Unpin,
    {
        match op(Pin::new(&mut self.inner), cx) {
            Poll::Ready(result) => {
                self.write.reset();
                Poll::Ready(result)
            }
            Poll::Pending if self.write.expired(cx) => Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "代理写入套接字超时",
            ))),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for WriteIdle<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for WriteIdle<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.poll_write_with(cx, |io, cx| io.poll_write(cx, buf))
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        self.poll_write_with(cx, |io, cx| io.poll_write_vectored(cx, bufs))
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_write_with(cx, AsyncWrite::poll_flush)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_write_with(cx, AsyncWrite::poll_shutdown)
    }
}

pub(crate) struct ClientListener(pub(crate) TcpListener);

impl Listener for ClientListener {
    type Io = WriteIdle<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let (stream, addr) = Listener::accept(&mut self.0).await;
        (WriteIdle::new(stream, LIMITS.idle), addr)
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.0.local_addr()
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ClientAddr(pub(super) SocketAddr);

impl Connected<IncomingStream<'_, ClientListener>> for ClientAddr {
    fn connect_info(stream: IncomingStream<'_, ClientListener>) -> Self {
        Self(*stream.remote_addr())
    }
}
