//! 相同条件的准备合并；播放短暂等待在途预取，最后等待者离开即撤销准备任务。

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use lxsc_proto::{Quality, Track};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::{Options, Playback, PlaybackError, Selected};
use crate::{
    db::{MAX_LOG_EVENTS, PlaybackEvent, now_ms},
    sources::Candidate,
};

#[derive(Clone, Default)]
pub(super) struct TraceEvents(Arc<Mutex<VecDeque<PlaybackEvent>>>);
impl TraceEvents {
    // 参数对应诊断事件的独立列，不接收可泄露直链或凭据的任意 JSON。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn event(
        &self,
        stage: &str,
        candidate: Option<&Candidate>,
        platform: Option<&str>,
        quality: Option<Quality>,
        cached: bool,
        error: Option<&str>,
        elapsed: Duration,
    ) {
        let mut events = self.0.lock().unwrap();
        if events.len() == MAX_LOG_EVENTS {
            events.pop_front();
        }
        events.push_back(PlaybackEvent {
            at: now_ms(),
            stage: stage.into(),
            instance_id: candidate.map(|c| c.id.clone()),
            platform: platform.map(str::to_owned),
            quality: quality.map(|q| q.to_string()),
            cached,
            error: error.map(str::to_owned),
            elapsed_ms: Some(elapsed.as_millis().min(i64::MAX as u128) as i64),
            ..Default::default()
        });
    }
    pub(super) fn extend(&self, values: Vec<PlaybackEvent>) {
        let mut events = self.0.lock().unwrap();
        events.extend(values);
        while events.len() > MAX_LOG_EVENTS {
            events.pop_front();
        }
    }
    pub(super) fn snapshot(&self) -> Vec<PlaybackEvent> {
        self.0.lock().unwrap().iter().cloned().collect()
    }
    pub(super) fn drain(&self) -> Vec<PlaybackEvent> {
        self.0.lock().unwrap().drain(..).collect()
    }
}

type ResultValue = (Result<Selected, PlaybackError>, Vec<PlaybackEvent>);
fn prefetch_key(track: &Track, quality: Quality, options: &Options) -> String {
    format!("{}:{}:{}", track.host_id(), quality, options.fingerprint)
}
pub(super) struct Flight {
    result: watch::Sender<Option<ResultValue>>,
    waiters: AtomicUsize,
    cancel: CancellationToken,
    trace: TraceEvents,
    // 只匹配曲目、音质和配置，不包含正式播放与预取不同的交付条件。
    prefetch_key: Option<String>,
}
impl Flight {
    fn join(&self) -> bool {
        !self.cancel.is_cancelled()
            && self
                .waiters
                .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                    (count > 0).then_some(count + 1)
                })
                .is_ok()
    }
}
pub(super) type FlightMap = Arc<Mutex<HashMap<String, Arc<Flight>>>>;
struct Waiter(Arc<Flight>, TraceEvents, bool);
impl Drop for Waiter {
    fn drop(&mut self) {
        if !self.2 {
            self.1.extend(self.0.trace.snapshot());
        }
        if self.0.waiters.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.cancel.cancel();
        }
    }
}
struct Worker {
    flights: FlightMap,
    key: String,
    flight: Arc<Flight>,
}
impl Drop for Worker {
    fn drop(&mut self) {
        let mut flights = self.flights.lock().unwrap();
        if flights
            .get(&self.key)
            .is_some_and(|current| Arc::ptr_eq(current, &self.flight))
        {
            flights.remove(&self.key);
        }
    }
}

impl Playback {
    async fn wait_for_prefetch(&self, track: &Track, quality: Quality, options: &Options) -> bool {
        if options.ttl == 0 {
            return false;
        }
        let key = prefetch_key(track, quality, options);
        let flight = self
            .0
            .flights
            .lock()
            .unwrap()
            .values()
            .find(|flight| flight.prefetch_key.as_ref() == Some(&key) && flight.join())
            .cloned();
        let Some(flight) = flight else {
            return false;
        };
        // 不把预取失败事件并入播放诊断；本等待者也保护预取免于客户端取消。
        let _waiter = Waiter(flight.clone(), TraceEvents::default(), true);
        let mut result = flight.result.subscribe();
        // 外层共享任务的取消覆盖此等待，prepare 的总截止不会被额外延长。
        let wait = self.prefetch_wait(track, quality, options.concurrency);
        tokio::time::timeout(wait, async {
            loop {
                if let Some((value, _)) = result.borrow_and_update().as_ref() {
                    break value.is_ok();
                }
                if result.changed().await.is_err() {
                    break false;
                }
            }
        })
        .await
        .unwrap_or(false)
    }

    pub(super) async fn resolve_shared(
        &self,
        track: Track,
        quality: Quality,
        options: Options,
        events: TraceEvents,
    ) -> Result<Selected, PlaybackError> {
        let key = format!(
            "{}:{}:{}",
            if options.prefetch {
                "prefetch"
            } else {
                "playback"
            },
            options.condition_key(&track),
            quality.as_str()
        );
        let (flight, leader) = {
            let mut flights = self.0.flights.lock().unwrap();
            match flights.get(&key).filter(|flight| flight.join()) {
                Some(flight) => (flight.clone(), false),
                None => {
                    let flight = Arc::new(Flight {
                        result: watch::channel(None).0,
                        waiters: AtomicUsize::new(1),
                        cancel: CancellationToken::new(),
                        trace: TraceEvents::default(),
                        prefetch_key: options
                            .prefetch
                            .then(|| prefetch_key(&track, quality, &options)),
                    });
                    flights.insert(key.clone(), flight.clone());
                    (flight, true)
                }
            }
        };
        let mut waiter = Waiter(flight.clone(), events.clone(), false);
        let mut result = flight.result.subscribe();
        if leader {
            let service = self.clone();
            let worker = Worker {
                flights: self.0.flights.clone(),
                key,
                flight: flight.clone(),
            };
            self.0.tasks.spawn(async move {
                let trace = worker.flight.trace.clone();
                let resolve = async {
                    if !options.prefetch
                        && service.wait_for_prefetch(&track, quality, &options).await
                        && let Some(selected) = service
                            .cached_url(
                                &track,
                                quality,
                                &options,
                                &options.condition_key(&track),
                                &trace,
                            )
                            .await?
                    {
                        return Ok(selected);
                    }
                    // 不继承预取的选择、评分或错误；未取到已验证缓存则正常选择。
                    service
                        .resolve(track, quality, options, trace.clone())
                        .await
                };
                let value = tokio::select! {
                    biased;
                    () = service.0.stop.cancelled() => Err(PlaybackError::busy()),
                    () = worker.flight.cancel.cancelled() => return,
                    value = resolve => value,
                };
                worker
                    .flight
                    .result
                    .send_replace(Some((value, trace.snapshot())));
            });
        }
        loop {
            if let Some((value, trace)) = result.borrow_and_update().clone() {
                waiter.2 = true;
                events.extend(trace);
                return value;
            }
            tokio::select! {biased;()=self.0.stop.cancelled()=>return Err(PlaybackError::busy()),changed=result.changed()=>{if changed.is_err(){return Err(PlaybackError::unavailable("timeout"));}}}
        }
    }
}
