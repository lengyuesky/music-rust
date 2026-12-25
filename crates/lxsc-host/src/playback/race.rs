//! 在单个请求内驱动有界竞速。所有 future 由请求持有，替换和退出同步归还许可。
use std::{
    collections::VecDeque,
    future::poll_fn,
    sync::{Arc, Mutex},
    task::Poll,
    time::Duration,
};

use futures_util::future::BoxFuture;
use lxsc_proto::{ErrorCode, Quality};
use tokio::time::{Instant, sleep_until};

use super::{
    Options, Playback, Selected,
    policy::{Policy, holds_back, quality_wait},
    selection::{Attempt, CrossHedge, Failure, Lane, Raced},
    work::TraceEvents,
};
use crate::{
    db::now_ms,
    settings::SourceSelection,
    sources::{HealthTier, SchedulePause},
};

struct Running<'a> {
    lane: Lane,
    quality: Quality,
    first: bool,
    launched: Instant,
    fetching: Arc<Mutex<Option<Instant>>>,
    result: BoxFuture<'a, Attempt>,
}

// 并发上限为 10，直接轮询即可按索引撤销某一个请求，不派生脱离播放生命周期的任务。
async fn next(active: &mut [Running<'_>]) -> (usize, Attempt) {
    poll_fn(|cx| {
        for (index, item) in active.iter_mut().enumerate() {
            if let Poll::Ready(value) = item.result.as_mut().poll(cx) {
                return Poll::Ready((index, value));
            }
        }
        Poll::Pending
    })
    .await
}

impl Running<'_> {
    fn elapsed(&self) -> Option<Duration> {
        self.fetching.lock().unwrap().map(|start| start.elapsed())
    }

    fn stall_at(&self, policy: &Policy) -> Option<Instant> {
        let started = *self.fetching.lock().unwrap();
        // 刚加入的 future 尚未轮询，先预约一次唤醒。到期再核实实际取链起点。
        let deadline = started.unwrap_or(self.launched) + policy.stall(&self.lane);
        (started.is_some() || deadline > Instant::now()).then_some(deadline)
    }

    fn stalled(&self, policy: &Policy) -> bool {
        self.elapsed()
            .is_some_and(|elapsed| elapsed >= policy.stall(&self.lane))
    }
}

impl Playback {
    pub(super) async fn race(
        &self,
        mut pending: VecDeque<Lane>,
        options: &Options,
        key: &str,
        events: &TraceEvents,
        mut cross: Option<&mut CrossHedge<'_>>,
    ) -> Raced {
        let mut failure = Failure::default();
        let mut throttled = false;
        let check_pause = |lane: &Lane, failure: &mut Failure| {
            let pause = self
                .0
                .sources
                .pause(&lane.candidate, &lane.track.platform)?;
            failure.merge(Failure::paused(pause));
            events.event(
                "source_paused",
                Some(&lane.candidate),
                Some(&lane.track.platform),
                lane.qualities.front().copied(),
                false,
                Some("paused"),
                Duration::ZERO,
            );
            Some(pause)
        };
        pending.retain(|lane| {
            let pause = check_pause(lane, &mut failure);
            throttled |= pause == Some(SchedulePause::Backoff);
            pause.is_none()
        });

        let concurrency = options.concurrency.max(1);
        let policy = self.policy(&mut pending, concurrency, throttled, false);
        let mut active: Vec<Running<'_>> = Vec::new();
        let mut best: Option<Selected> = None;
        let mut grace = None;
        let mut deferred = VecDeque::new();
        let mut refresh = VecDeque::new();
        let mut retrying = false;
        let mut refreshed = false;
        let mut first = true;
        let mut budget = policy.initial;
        let mut hedge = None;
        let mut explore = false;
        let started = Instant::now();
        let mut replace_after = started;
        let mut watch_stalls = cross.is_some();
        let mut searching = false;
        loop {
            while best.is_none() && active.len() < concurrency && budget > 0 {
                let healthy = active
                    .iter()
                    .any(|r| r.lane.candidate.health == HealthTier::Healthy);
                if pending
                    .front()
                    .is_none_or(|l| holds_back(l.candidate.health, healthy, explore))
                {
                    break;
                }
                let mut lane = pending.pop_front().unwrap();
                failure.had_candidate = true;
                let quality = lane.qualities.pop_front().expect("候选音质链非空");
                let fetching = Arc::new(Mutex::new(None));
                let progress = fetching.clone();
                let request = lane.clone();
                active.push(Running {
                    lane,
                    quality,
                    first,
                    fetching,
                    launched: Instant::now(),
                    result: Box::pin(async move {
                        self.attempt_tracked(&request, quality, options, key, events, &progress)
                            .await
                    }),
                });
                budget -= 1;
            }
            first = false;
            if let Some(selected) = &best {
                let wait = active
                    .iter()
                    .filter(|r| r.quality.rank() > selected.quality.rank())
                    .map(|r| quality_wait(selected.quality, &r.lane))
                    .max();
                if options.selection == SourceSelection::Speed || wait.is_none() {
                    break;
                }
                // 更好的成功可以缩短剩余等待，不能重启音质窗口。
                let until = Instant::now() + wait.unwrap();
                // 主力预算到期前优先交付已验证的低档，避免转入兜底时丢弃它。
                let until = cross
                    .as_ref()
                    .and_then(|c| c.deadline)
                    .map_or(until, |at| at.min(until));
                grace = Some(grace.map_or(until, |old: Instant| old.min(until)));
            }
            if active.is_empty() {
                if pending.is_empty() && !deferred.is_empty() {
                    pending = std::mem::take(&mut deferred);
                    retrying = true;
                }
                if pending.is_empty() && !refreshed && !refresh.is_empty() {
                    pending = std::mem::take(&mut refresh);
                    refreshed = true;
                    retrying = true;
                }
                if pending.is_empty() {
                    return Err(failure);
                }
                budget = policy.batch;
                explore = false;
                hedge = None;
                continue;
            }
            let can_expand = best.is_none() && !pending.is_empty();
            if can_expand && active.len() < concurrency {
                hedge.get_or_insert_with(|| Instant::now() + policy.delay);
            } else {
                hedge = None;
            }
            let stall = if watch_stalls && best.is_none() {
                if cross.as_ref().is_some_and(|c| c.immediate) {
                    Some(started)
                } else {
                    active.iter().filter_map(|r| r.stall_at(&policy)).min()
                }
            } else {
                None
            };
            // 不撤销唯一在途请求，不让降级、重试或同源降档挤掉健康源。
            let replace = if can_expand
                && !retrying
                && concurrency > 1
                && active.len() == concurrency
                && pending.front().is_some_and(|l| {
                    l.candidate.health == HealthTier::Healthy
                        && active.iter().all(|r| {
                            r.lane.candidate.id != l.candidate.id
                                || r.lane.track.platform != l.track.platform
                        })
                }) {
                active
                    .iter()
                    .enumerate()
                    // 一次替换后保留仍在途的最早一路，避免整体变慢时不断撤销即将完成的请求。
                    .skip(usize::from(!deferred.is_empty()))
                    .filter(|(_, r)| r.lane.candidate.health == HealthTier::Healthy)
                    .filter_map(|(i, r)| r.stall_at(&policy).map(|at| (at.max(replace_after), i)))
                    .min()
            } else {
                None
            };
            let deadline = [grace, hedge, replace.map(|(at, _)| at), stall]
                .into_iter()
                .flatten()
                .min();
            let completed = tokio::select! {
                biased;
                result = next(&mut active) => Some(result),
                lane = async { cross.as_mut()?.early_lane(&self.0.sources, options.selection).await }, if searching && best.is_none() => {
                    searching = false;
                    if let Some(lane) = lane {
                        // 与原平台使用同一组在途请求、慢源替换、重试和音质等待窗口。
                        pending.push_front(lane);
                        budget = 1;
                    }
                    continue;
                }
                () = async { sleep_until(deadline.unwrap()).await }, if deadline.is_some() => None,
            };
            let Some((index, result)) = completed else {
                if best.is_some() {
                    break;
                }
                if let Some(cross) = &cross
                    && watch_stalls
                    && (cross.immediate || active.iter().any(|r| r.stalled(&policy)))
                {
                    watch_stalls = false;
                    searching = true;
                    events.event(
                        "cross_hedge",
                        None,
                        Some(&cross.track.platform),
                        Some(cross.quality),
                        false,
                        None,
                        started.elapsed(),
                    );
                    continue;
                }
                if let Some((at, index)) = replace
                    && at <= Instant::now()
                {
                    // 排队期间可能刚进入限流，跳过暂停项再决定是否需要腾出名额。
                    if check_pause(&pending[0], &mut failure).is_some() {
                        pending.pop_front();
                        continue;
                    }
                    let item = &active[index];
                    if let Some(elapsed) = item.elapsed()
                        && elapsed >= policy.stall(&item.lane)
                    {
                        let mut item = active.remove(index);
                        if self.fingerprint() == options.fingerprint {
                            self.0.sources.outpaced(
                                &item.lane.candidate,
                                &item.lane.track.platform,
                                elapsed,
                            );
                        }
                        events.event(
                            "source_replaced",
                            Some(&item.lane.candidate),
                            Some(&item.lane.track.platform),
                            Some(item.quality),
                            false,
                            None,
                            elapsed,
                        );
                        item.lane.qualities.push_front(item.quality);
                        deferred.push_back(item.lane);
                        budget = 1;
                        replace_after = Instant::now() + policy.delay;
                    }
                } else if hedge.is_some_and(|at| at <= Instant::now()) {
                    budget = policy.batch;
                    explore = true;
                    hedge = None;
                }
                continue;
            };
            let Running {
                lane,
                quality,
                first: initial,
                ..
            } = active.remove(index);
            match result {
                Ok(selected) => {
                    if best.is_none()
                        && initial
                        && let Some(key) = &policy.history
                        && self.fingerprint() == options.fingerprint
                        && let Some(history) = self.0.caches.lock().unwrap().waves.get_mut(key)
                    {
                        history.record(now_ms(), started.elapsed());
                    }
                    if best
                        .as_ref()
                        .is_none_or(|old| selected.quality.rank() > old.quality.rank())
                    {
                        best = Some(selected);
                    }
                }
                Err(miss) => {
                    if let Some(error) = miss.fatal {
                        if let Some(selected) = best {
                            return Ok(selected);
                        }
                        return Err(Failure {
                            inconclusive: true,
                            local: true,
                            busy: error.0.code == ErrorCode::Busy,
                            decoder_unavailable: error.0.reason.as_deref()
                                == Some("decoder_unavailable"),
                            ..failure
                        });
                    }
                    budget = (budget + 1).min(policy.batch);
                    if best.is_some() {
                        continue;
                    }
                    if miss.refresh && !refreshed {
                        let mut retry = lane.clone();
                        retry.qualities = vec![quality].into();
                        refresh.push_back(retry);
                    }
                    let can_downgrade = !miss.stop && !lane.qualities.is_empty();
                    if let Some(other) = cross
                        .as_mut()
                        .filter(|c| c.track.platform != lane.track.platform)
                    {
                        other.failure.merge(miss.failure);
                        if can_downgrade {
                            other.defer_lower(lane);
                        }
                        // 提前尝试失败时，把空位还给被替换的原平台请求。
                        if pending.is_empty() && !deferred.is_empty() {
                            pending = std::mem::take(&mut deferred);
                            retrying = true;
                        }
                    } else {
                        failure.merge(miss.failure);
                        if can_downgrade {
                            pending.push_back(lane);
                        }
                    }
                }
            }
        }
        if !options.prefetch && !active.is_empty() && self.fingerprint() == options.fingerprint {
            for item in active {
                if let Some(elapsed) = item.elapsed() {
                    self.0.sources.outpaced(
                        &item.lane.candidate,
                        &item.lane.track.platform,
                        elapsed,
                    );
                }
            }
        }
        Ok(best.expect("只有已有可播放结果才能结束竞速"))
    }
}
