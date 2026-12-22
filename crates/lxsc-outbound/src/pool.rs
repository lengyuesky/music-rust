//! 短时空闲池：只接收完整读体后的连接；池项独占驱动，过期和丢弃都真正断开。

use std::{
    collections::VecDeque,
    io,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use http_body::{Body, Frame, SizeHint};
use hyper::client::conn::http1::SendRequest;
use reqwest::{Body as RequestBody, Url};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    task::JoinHandle,
    time::Instant,
};

use crate::{Bytes, RequestOptions, RequestPolicy, transport::BoxedIo};

#[derive(Clone, Eq, PartialEq)]
pub(crate) struct Key {
    scheme: String,
    host: String,
    port: u16,
    allow_private: bool,
    insecure: bool,
}

impl Key {
    pub(crate) fn new(url: &Url, options: RequestOptions, policy: RequestPolicy) -> Self {
        Self {
            scheme: url.scheme().into(),
            host: url.host_str().expect("已校验主机").into(),
            port: url.port_or_known_default().expect("已校验端口"),
            allow_private: policy.allow_private,
            insecure: options.insecure,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Config {
    pub(crate) idle_timeout: Duration,
    pub(crate) per_key: usize,
    pub(crate) total: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            idle_timeout: Duration::from_secs(15),
            per_key: 2,
            total: 32,
        }
    }
}

pub(crate) struct Pool {
    idle: Mutex<Vec<Idle>>,
    next_id: AtomicU64,
    config: Config,
}

struct Idle {
    id: u64,
    key: Key,
    expires: Instant,
    connection: Connection,
    _expiry: ConnectionTask,
}

impl Pool {
    pub(crate) fn new(config: Config) -> Self {
        Self {
            idle: Mutex::new(Vec::new()),
            next_id: AtomicU64::new(0),
            config,
        }
    }

    pub(crate) fn take(&self, key: &Key) -> Option<Connection> {
        let mut idle = self.idle.lock().expect("空闲池锁未中毒");
        // 定时清理是主动关闭的保证；取用时再检查期限，防止调度延迟造成过期复用。
        idle.retain(|entry| entry.expires > Instant::now() && entry.connection.usable());
        let index = idle.iter().rposition(|entry| &entry.key == key)?;
        Some(idle.swap_remove(index).connection)
    }

    pub(crate) fn put(self: &Arc<Self>, key: Key, connection: Connection) {
        if !connection.usable() {
            return;
        }
        let mut idle = self.idle.lock().expect("空闲池锁未中毒");
        idle.retain(|entry| entry.expires > Instant::now() && entry.connection.usable());
        if idle.len() >= self.config.total
            || idle.iter().filter(|entry| entry.key == key).count() >= self.config.per_key
        {
            return;
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let expires = Instant::now() + self.config.idle_timeout;
        let weak = Arc::downgrade(self);
        let expiry = ConnectionTask(tokio::spawn(async move {
            tokio::time::sleep_until(expires).await;
            if let Some(pool) = weak.upgrade() {
                let mut idle = pool.idle.lock().expect("空闲池锁未中毒");
                if let Some(index) = idle.iter().position(|entry| entry.id == id) {
                    // 删除即中止驱动，不等待下一次请求；清理任务只弱引用池。
                    idle.swap_remove(index);
                }
            }
        }));
        idle.push(Idle {
            id,
            key,
            expires,
            connection,
            _expiry: expiry,
        });
    }
}

pub(crate) struct ConnectionTask(pub(crate) JoinHandle<()>);

impl Drop for ConnectionTask {
    fn drop(&mut self) {
        // JoinHandle 默认分离任务，必须中止才能保证取消/提前丢弃立即断开。
        self.0.abort();
    }
}

pub(crate) struct Connection {
    pub(crate) sender: SendRequest<RetainedBody>,
    pub(crate) task: ConnectionTask,
    pub(crate) activity: Arc<Activity>,
}

impl Connection {
    pub(crate) fn usable(&self) -> bool {
        !self.sender.is_closed() && !self.task.0.is_finished()
    }

    pub(crate) async fn stop(&mut self) {
        self.task.0.abort();
        // 重试复用同一请求体前，确认旧驱动不再轮询它。
        let _ = (&mut self.task.0).await;
    }
}

#[derive(Default)]
pub(crate) struct Activity {
    pub(crate) written: AtomicU64,
    pub(crate) read: AtomicU64,
}

impl Activity {
    pub(crate) fn snapshot(&self) -> (u64, u64) {
        (
            self.written.load(Ordering::Relaxed),
            self.read.load(Ordering::Relaxed),
        )
    }
}

/// 写计数位于原始 TCP 外层，读计数位于目标 TLS 外层。
/// TLS 可能先写出部分密文再返回错误，不能用明文 poll_write 的返回值证明未发送。
/// 握手字节通过每次请求的计数快照排除；TLS 控制帧只会使未发送判定更保守。
pub(crate) struct ObservedIo {
    inner: BoxedIo,
    activity: Arc<Activity>,
    http: bool,
}

impl ObservedIo {
    pub(crate) fn wire(inner: BoxedIo, activity: Arc<Activity>) -> Self {
        Self {
            inner,
            activity,
            http: false,
        }
    }

    pub(crate) fn http(inner: BoxedIo, activity: Arc<Activity>) -> Self {
        Self {
            inner,
            activity,
            http: true,
        }
    }
}

impl AsyncRead for ObservedIo {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.inner).poll_read(cx, buf);
        if self.http {
            self.activity
                .read
                .fetch_add((buf.filled().len() - before) as u64, Ordering::Relaxed);
        }
        result
    }
}

impl AsyncWrite for ObservedIo {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.inner).poll_write(cx, buf);
        if !self.http
            && let Poll::Ready(Ok(n)) = result
        {
            self.activity.written.fetch_add(n as u64, Ordering::Relaxed);
        }
        result
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.inner).poll_write_vectored(cx, bufs);
        if !self.http
            && let Poll::Ready(Ok(n)) = result
        {
            self.activity.written.fetch_add(n as u64, Ordering::Relaxed);
        }
        result
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// 只在尚未写出任何 HTTP 字节时保留已轮询的帧（Bytes 为浅克隆）。
/// 因而连流式、不可克隆的请求体也能在确定未发送时恢复；一旦写出就不再记录。
#[derive(Clone)]
pub(crate) struct SharedBody(Arc<Mutex<BodyState>>);

struct BodyState {
    inner: RequestBody,
    saved: VecDeque<Frame<Bytes>>,
    pending: VecDeque<Frame<Bytes>>,
    failed: bool,
}

impl SharedBody {
    pub(crate) fn new(inner: RequestBody) -> Self {
        Self(Arc::new(Mutex::new(BodyState {
            inner,
            saved: VecDeque::new(),
            pending: VecDeque::new(),
            failed: false,
        })))
    }

    pub(crate) fn rewind(&self) -> bool {
        let mut state = self.0.lock().expect("请求体锁未中毒");
        if state.failed {
            return false;
        }
        let mut saved = std::mem::take(&mut state.saved);
        saved.append(&mut state.pending);
        state.pending = saved;
        true
    }

    pub(crate) fn attempt(&self, activity: Arc<Activity>) -> RetainedBody {
        let start = activity.written.load(Ordering::Relaxed);
        RetainedBody {
            shared: self.clone(),
            activity,
            start,
        }
    }
}

pub(crate) struct RetainedBody {
    shared: SharedBody,
    activity: Arc<Activity>,
    start: u64,
}

impl Body for RetainedBody {
    type Data = Bytes;
    type Error = reqwest::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let mut state = self.shared.0.lock().expect("请求体锁未中毒");
        let unsent = self.activity.written.load(Ordering::Relaxed) == self.start;
        if !unsent {
            state.saved.clear();
        }
        let frame = match state.pending.pop_front() {
            Some(frame) => Poll::Ready(Some(Ok(frame))),
            None => Pin::new(&mut state.inner).poll_frame(cx),
        };
        match &frame {
            Poll::Ready(Some(Ok(frame))) if unsent => {
                if let Some(data) = frame.data_ref() {
                    state.saved.push_back(Frame::data(data.clone()));
                } else if let Some(trailers) = frame.trailers_ref() {
                    state.saved.push_back(Frame::trailers(trailers.clone()));
                }
            }
            Poll::Ready(Some(Err(_))) => state.failed = true,
            _ => {}
        }
        frame
    }

    fn is_end_stream(&self) -> bool {
        let state = self.shared.0.lock().expect("请求体锁未中毒");
        state.pending.is_empty() && state.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        let state = self.shared.0.lock().expect("请求体锁未中毒");
        let mut hint = state.inner.size_hint();
        let pending: u64 = state
            .pending
            .iter()
            .filter_map(Frame::data_ref)
            .map(|data| data.len() as u64)
            .sum();
        if let Some(upper) = hint.upper().and_then(|n| n.checked_add(pending)) {
            hint.set_upper(upper);
        }
        hint.set_lower(hint.lower().saturating_add(pending));
        hint
    }
}
