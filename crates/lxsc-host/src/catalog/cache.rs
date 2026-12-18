//! 固定容量缓存与在途合并。成功/失败均从完成时开始计时，命中不续期；最后一个等待者离开才取消上游。

use std::{
    collections::HashMap,
    future::Future,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures_util::FutureExt;
use tokio::sync::watch;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use super::{CatalogError, CatalogResult, Clock};

#[derive(Clone, Copy)]
pub(crate) struct Policy {
    pub(crate) ttl: Duration,
    pub(crate) failures: bool,
    /// 整榜一旦开始便在宿主生命周期内完成；页面离开不会留下半份快照。
    pub(crate) keep_alive: bool,
    pub(crate) deadline: Duration,
}

pub(crate) struct Fetched<V> {
    pub(crate) value: V,
    pub(crate) cache: bool,
}

impl<V> Fetched<V> {
    pub(crate) fn cached(value: V) -> Self {
        Self { value, cache: true }
    }
}

pub(crate) struct RequestCache<V>(Arc<Shared<V>>);

impl<V> Clone for RequestCache<V> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

struct Shared<V> {
    inner: Mutex<Inner<V>>,
    capacity: usize,
    clock: Arc<dyn Clock>,
    shutdown: CancellationToken,
    tasks: TaskTracker,
}

struct Inner<V> {
    entries: HashMap<String, Entry<V>>,
    flights: HashMap<String, Arc<Flight<V>>>,
    serial: u64,
}

struct Entry<V> {
    value: CatalogResult<V>,
    expires: i64,
    touched: u64,
}

struct Flight<V> {
    result: watch::Sender<Option<CatalogResult<V>>>,
    cancel: CancellationToken,
    waiters: AtomicUsize,
    keep_alive: bool,
}

struct Waiter<V> {
    cache: RequestCache<V>,
    key: String,
    flight: Arc<Flight<V>>,
}

impl<V> Drop for Waiter<V> {
    fn drop(&mut self) {
        let mut inner = self.cache.0.inner.lock().unwrap();
        if self.flight.waiters.fetch_sub(1, Ordering::AcqRel) == 1 && !self.flight.keep_alive {
            self.flight.cancel.cancel();
            if inner
                .flights
                .get(&self.key)
                .is_some_and(|flight| Arc::ptr_eq(flight, &self.flight))
            {
                inner.flights.remove(&self.key);
            }
        }
    }
}

impl<V: Clone + Send + Sync + 'static> RequestCache<V> {
    pub(crate) fn new(
        capacity: usize,
        clock: Arc<dyn Clock>,
        shutdown: CancellationToken,
        tasks: TaskTracker,
    ) -> Self {
        Self(Arc::new(Shared {
            inner: Mutex::new(Inner {
                entries: HashMap::new(),
                flights: HashMap::new(),
                serial: 0,
            }),
            capacity,
            clock,
            shutdown,
            tasks,
        }))
    }

    pub(crate) fn peek(&self, key: &str) -> Option<CatalogResult<V>> {
        let mut inner = self.0.inner.lock().unwrap();
        if inner
            .entries
            .get(key)
            .is_some_and(|entry| entry.expires <= self.0.clock.now_ms())
        {
            inner.entries.remove(key);
        }
        inner.entries.get(key).map(|entry| entry.value.clone())
    }

    pub(crate) async fn load<F, Fut>(
        &self,
        key: String,
        policy: Policy,
        fetch: F,
    ) -> CatalogResult<V>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = CatalogResult<Fetched<V>>> + Send + 'static,
    {
        if self.0.shutdown.is_cancelled() {
            return Err(CatalogError::cancelled());
        }
        let (flight, mut result) = {
            let mut inner = self.0.inner.lock().unwrap();
            let now = self.0.clock.now_ms();
            if inner
                .entries
                .get(&key)
                .is_some_and(|entry| entry.expires <= now)
            {
                inner.entries.remove(&key);
            }
            inner.serial = inner.serial.wrapping_add(1);
            let serial = inner.serial;
            if let Some(entry) = inner.entries.get_mut(&key) {
                entry.touched = serial;
                return entry.value.clone();
            }
            let flight = if let Some(flight) = inner.flights.get(&key) {
                flight.clone()
            } else {
                let (result, _) = watch::channel(None);
                let flight = Arc::new(Flight {
                    result,
                    cancel: CancellationToken::new(),
                    waiters: AtomicUsize::new(0),
                    keep_alive: policy.keep_alive,
                });
                inner.flights.insert(key.clone(), flight.clone());
                let cache = self.clone();
                let work_key = key.clone();
                let work_flight = flight.clone();
                self.0.tasks.spawn(async move {
                    let value = tokio::select! {
                        biased;
                        _ = cache.0.shutdown.cancelled() => Err(CatalogError::cancelled()),
                        _ = work_flight.cancel.cancelled() => Err(CatalogError::cancelled()),
                        value = tokio::time::timeout(policy.deadline, std::panic::AssertUnwindSafe(async move { fetch().await }).catch_unwind()) => match value {
                            Ok(Ok(value)) => value,
                            Ok(Err(_)) => Err(CatalogError::internal("共享曲库请求异常结束")),
                            Err(_) => Err(CatalogError::timeout()),
                        },
                    };
                    let (result, ttl) = match value {
                        Ok(value) => (Ok(value.value), if value.cache { policy.ttl } else { Duration::ZERO }),
                        Err(error) => {
                            let ttl = if policy.failures && error.cacheable_failure() { Duration::from_secs(30) } else { Duration::ZERO };
                            (Err(error), ttl)
                        }
                    };
                    {
                        let mut inner = cache.0.inner.lock().unwrap();
                        // 旧任务在最后一个等待者取消后已被移除；迟到的收尾不能污染后来同键的新任务。
                        if inner.flights.get(&work_key).is_some_and(|flight| Arc::ptr_eq(flight, &work_flight)) {
                            inner.flights.remove(&work_key);
                            if !ttl.is_zero() && !cache.0.shutdown.is_cancelled() && !work_flight.cancel.is_cancelled() {
                                if inner.entries.len() >= cache.0.capacity
                                    && let Some(oldest) = inner.entries.iter().min_by_key(|(_, entry)| entry.touched).map(|(key, _)| key.clone()) {
                                    inner.entries.remove(&oldest);
                                }
                                inner.serial = inner.serial.wrapping_add(1);
                                let touched = inner.serial;
                                let ttl_ms = i64::try_from(ttl.as_millis()).unwrap_or(i64::MAX);
                                inner.entries.insert(work_key, Entry { value: result.clone(), expires: cache.0.clock.now_ms().saturating_add(ttl_ms), touched });
                            }
                        }
                    }
                    work_flight.result.send_replace(Some(result));
                });
                flight
            };
            flight.waiters.fetch_add(1, Ordering::Relaxed);
            let result = flight.result.subscribe();
            (flight, result)
        };
        let _waiter = Waiter {
            cache: self.clone(),
            key,
            flight,
        };
        loop {
            if let Some(value) = result.borrow_and_update().clone() {
                return value;
            }
            if result.changed().await.is_err() {
                return Err(CatalogError::cancelled());
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn waiters(&self, key: &str) -> usize {
        self.0
            .inner
            .lock()
            .unwrap()
            .flights
            .get(key)
            .map_or(0, |flight| flight.waiters.load(Ordering::Acquire))
    }
}
