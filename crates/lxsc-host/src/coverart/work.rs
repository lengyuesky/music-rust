//! 合并同一封面的并发抓取，控制上游/用户并发、等待者和短期失败结论。
//! 最后一位等待者取消时中止任务；单个等待者取消不会影响仍在等待的其他人。

use std::{
    collections::HashMap,
    future::Future,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use tokio::{
    sync::{Semaphore, watch},
    task::AbortHandle,
    time::{Instant, timeout},
};

use super::{CoverFailure, image::CoverImage};

const CONCURRENT: usize = 8;
const QUEUE: usize = 64;
const USER_CONCURRENT: usize = 4;
const USER_QUEUE: usize = 32;
const MAX_WAITERS: usize = 256;
const MAX_SHARED_WAITERS: usize = 64;
const MAX_FAILURES: usize = 512;
const FAILURE_TTL: Duration = Duration::from_secs(30);
const QUEUE_TIMEOUT: Duration = Duration::from_secs(2);
pub(crate) const OPERATION_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Clone)]
pub(crate) struct SharedWork {
    inner: Arc<Inner>,
}

struct Inner {
    state: Mutex<State>,
    permits: Arc<Semaphore>,
}

#[derive(Default)]
struct State {
    calls: HashMap<String, Arc<Call>>,
    users: HashMap<i64, UserAdmission>,
    failures: HashMap<String, Failure>,
    waiters: usize,
    jobs: usize,
    clock: u64,
}

struct UserAdmission {
    jobs: usize,
    permits: Arc<Semaphore>,
}
struct Failure {
    cause: CoverFailure,
    until: Instant,
    used: u64,
}
struct Call {
    id: u64,
    waiters: AtomicUsize,
    receiver: watch::Receiver<Option<Result<CoverImage, CoverFailure>>>,
    abort: AbortHandle,
}

impl SharedWork {
    pub(crate) fn new() -> Self {
        Self {
            inner: Arc::new(Inner {
                state: Mutex::default(),
                permits: Arc::new(Semaphore::new(CONCURRENT)),
            }),
        }
    }

    pub(crate) async fn load<F, Fut>(
        &self,
        user: i64,
        key: String,
        fetch: F,
    ) -> Result<CoverImage, CoverFailure>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<CoverImage, CoverFailure>> + Send + 'static,
    {
        let call = {
            let mut state = self.inner.state.lock().map_err(|_| CoverFailure::Cache)?;
            state.clock += 1;
            let used = state.clock;
            if let Some(failure) = state.failures.get_mut(&key) {
                if Instant::now() < failure.until {
                    failure.used = used;
                    return Err(failure.cause);
                }
                state.failures.remove(&key);
            }
            if state.waiters >= MAX_WAITERS {
                return Err(CoverFailure::Busy);
            }
            let call = if let Some(call) = state.calls.get(&key) {
                if call.waiters.load(Ordering::Relaxed) >= MAX_SHARED_WAITERS {
                    return Err(CoverFailure::Busy);
                }
                call.clone()
            } else {
                if state.jobs >= CONCURRENT + QUEUE
                    || state
                        .users
                        .get(&user)
                        .is_some_and(|entry| entry.jobs >= USER_CONCURRENT + USER_QUEUE)
                {
                    return Err(CoverFailure::Busy);
                }
                state.jobs += 1;
                let admission = state.users.entry(user).or_insert_with(|| UserAdmission {
                    jobs: 0,
                    permits: Arc::new(Semaphore::new(USER_CONCURRENT)),
                });
                admission.jobs += 1;
                let user_permits = admission.permits.clone();
                let global_permits = self.inner.permits.clone();
                let (sender, receiver) = watch::channel(None);
                let inner = self.inner.clone();
                let task_key = key.clone();
                let job = Job {
                    inner: Arc::downgrade(&inner),
                    user,
                    key: task_key.clone(),
                    id: used,
                };
                let task = tokio::spawn(async move {
                    let _lifetime = job;
                    let result = timeout(OPERATION_TIMEOUT, async {
                        let (_user, _global) = timeout(QUEUE_TIMEOUT, async {
                            let user = user_permits
                                .acquire_owned()
                                .await
                                .map_err(|_| CoverFailure::Busy)?;
                            let global = global_permits
                                .acquire_owned()
                                .await
                                .map_err(|_| CoverFailure::Busy)?;
                            Ok::<_, CoverFailure>((user, global))
                        })
                        .await
                        .map_err(|_| CoverFailure::Busy)??;
                        fetch().await
                    })
                    .await
                    .unwrap_or(Err(CoverFailure::Timeout));
                    if let Err(cause) = result
                        && cause.cacheable()
                        && let Ok(mut state) = inner.state.lock()
                        && state
                            .calls
                            .get(&task_key)
                            .is_some_and(|call| call.id == used)
                    {
                        state.clock += 1;
                        let used = state.clock;
                        state.failures.insert(
                            task_key,
                            Failure {
                                cause,
                                until: Instant::now() + FAILURE_TTL,
                                used,
                            },
                        );
                        while state.failures.len() > MAX_FAILURES {
                            let Some(old) = state
                                .failures
                                .iter()
                                .min_by_key(|(_, failure)| failure.used)
                                .map(|(key, _)| key.clone())
                            else {
                                break;
                            };
                            state.failures.remove(&old);
                        }
                    }
                    sender.send_replace(Some(result));
                });
                let call = Arc::new(Call {
                    id: used,
                    waiters: AtomicUsize::new(0),
                    receiver,
                    abort: task.abort_handle(),
                });
                // 仅保存 AbortHandle；JoinHandle 可分离，但最后等待者和 Job 都有明确的回收路径。
                state.calls.insert(key.clone(), call.clone());
                call
            };
            call.waiters.fetch_add(1, Ordering::Relaxed);
            state.waiters += 1;
            call
        };
        let _waiter = Waiter {
            inner: Arc::downgrade(&self.inner),
            key,
            call: call.clone(),
        };
        let mut receiver = call.receiver.clone();
        loop {
            let result = receiver.borrow().clone();
            if let Some(result) = result {
                return result;
            }
            if receiver.changed().await.is_err() {
                return Err(CoverFailure::Cache);
            }
        }
    }
}

struct Waiter {
    inner: Weak<Inner>,
    key: String,
    call: Arc<Call>,
}
impl Drop for Waiter {
    fn drop(&mut self) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        let Ok(mut state) = inner.state.lock() else {
            return;
        };
        state.waiters -= 1;
        if self.call.waiters.fetch_sub(1, Ordering::Relaxed) == 1
            && state
                .calls
                .get(&self.key)
                .is_some_and(|call| call.id == self.call.id)
        {
            state.calls.remove(&self.key);
            self.call.abort.abort();
        }
    }
}

struct Job {
    inner: Weak<Inner>,
    user: i64,
    key: String,
    id: u64,
}
impl Drop for Job {
    fn drop(&mut self) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        let Ok(mut state) = inner.state.lock() else {
            return;
        };
        if state
            .calls
            .get(&self.key)
            .is_some_and(|call| call.id == self.id)
        {
            state.calls.remove(&self.key);
        }
        state.jobs -= 1;
        if let Some(admission) = state.users.get_mut(&self.user) {
            admission.jobs -= 1;
            if admission.jobs == 0 {
                state.users.remove(&self.user);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coverart::image;
    use tokio::{sync::oneshot, task::yield_now};

    #[tokio::test]
    async fn 后台任务开始前取消也会归还预留名额() {
        let work = SharedWork::new();
        let mut request = Box::pin(work.load(1, "unpolled".into(), || {
            std::future::pending::<Result<CoverImage, CoverFailure>>()
        }));
        assert!(futures_util::poll!(request.as_mut()).is_pending());
        drop(request);
        timeout(Duration::from_secs(1), async {
            loop {
                if work.inner.state.lock().unwrap().jobs == 0 {
                    break;
                }
                yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(work.inner.state.lock().unwrap().users.is_empty());
    }

    #[tokio::test]
    async fn 同一封面的并发合并且一位取消不会中止其他等待者() {
        let work = SharedWork::new();
        let (started, seen) = oneshot::channel();
        let (release, ready) = oneshot::channel();
        let first = tokio::spawn({
            let work = work.clone();
            async move {
                work.load(1, "same".into(), || async {
                    started.send(()).unwrap();
                    ready.await.unwrap();
                    Ok(image::placeholder(None))
                })
                .await
            }
        });
        seen.await.unwrap();
        let second = tokio::spawn({
            let work = work.clone();
            async move {
                work.load(2, "same".into(), || async { panic!("不应再次抓取") })
                    .await
            }
        });
        loop {
            if work.inner.state.lock().unwrap().waiters == 2 {
                break;
            }
            yield_now().await;
        }
        first.abort();
        let _ = first.await;
        release.send(()).unwrap();
        assert!(second.await.unwrap().is_ok());
        assert_eq!(work.inner.state.lock().unwrap().waiters, 0);
    }

    #[tokio::test]
    async fn 所有等待者取消时任务及时中止且名额归还() {
        struct Marker(Option<oneshot::Sender<()>>);
        impl Drop for Marker {
            fn drop(&mut self) {
                if let Some(sender) = self.0.take() {
                    let _ = sender.send(());
                }
            }
        }
        let work = SharedWork::new();
        let (started, seen) = oneshot::channel();
        let (stopped, closed) = oneshot::channel();
        let request = tokio::spawn({
            let work = work.clone();
            async move {
                work.load(1, "cancel".into(), || async {
                    let _marker = Marker(Some(stopped));
                    started.send(()).unwrap();
                    std::future::pending::<Result<CoverImage, CoverFailure>>().await
                })
                .await
            }
        });
        seen.await.unwrap();
        request.abort();
        let _ = request.await;
        timeout(Duration::from_secs(1), closed)
            .await
            .unwrap()
            .unwrap();
        loop {
            if work.inner.state.lock().unwrap().jobs == 0 {
                break;
            }
            yield_now().await;
        }
        assert!(work.inner.state.lock().unwrap().users.is_empty());
    }

    #[tokio::test]
    async fn 失败结论短期缓存且命中不延长结论() {
        let work = SharedWork::new();
        assert!(matches!(
            work.load(1, "failed".into(), || async { Err(CoverFailure::Upstream) })
                .await,
            Err(CoverFailure::Upstream)
        ));
        assert!(matches!(
            work.load(2, "failed".into(), || async {
                panic!("负缓存期间不能再次抓取")
            })
            .await,
            Err(CoverFailure::Upstream)
        ));
        {
            let mut state = work.inner.state.lock().unwrap();
            state.failures.get_mut("failed").unwrap().until = Instant::now();
        }
        assert!(
            work.load(1, "failed".into(), || async {
                Ok(image::placeholder(None))
            })
            .await
            .is_ok()
        );
    }
}
