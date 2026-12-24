//! 正式竞速与只读调度预览共用的策略。只用实际首波反馈估算下一波时间。
use std::{collections::VecDeque, time::Duration};

use lxsc_proto::Quality;

use super::{Playback, selection::Lane};
use crate::{db::now_ms, sources::HealthTier};

const HISTORY_TTL: i64 = 30 * 60_000;
const COLD_MS: u64 = 250;
const EXPLORE_EVERY: u64 = 20;

#[derive(Default)]
pub(super) struct WaveHistory {
    rounds: u64,
    first: VecDeque<(i64, u64)>,
}

impl WaveHistory {
    pub(super) fn record(&mut self, now: i64, elapsed: Duration) {
        if self.first.len() == 32 {
            self.first.pop_front();
        }
        self.first.push_back((now, elapsed.as_millis() as u64));
    }

    fn delay_ms(&self, now: i64) -> u64 {
        let mut times: Vec<_> = self
            .first
            .iter()
            .filter(|(at, _)| (0..HISTORY_TTL).contains(&(now - at)))
            .map(|(_, ms)| *ms)
            .collect();
        if times.len() < 4 {
            return COLD_MS;
        }
        times.sort_unstable();
        (times[(times.len() * 9).div_ceil(10) - 1] + 10).clamp(100, 500)
    }
}

pub(super) struct Policy {
    pub initial: usize,
    pub batch: usize,
    pub delay: Duration,
    pub history: Option<(String, Quality)>,
}

impl Playback {
    /// 调用前已经排除暂停项。预览可查看下一次探索，但不消耗轮次。
    pub(super) fn policy(
        &self,
        lanes: &mut VecDeque<Lane>,
        concurrency: usize,
        throttled: bool,
        preview: bool,
    ) -> Policy {
        let mut policy = Policy {
            initial: 2.min(concurrency),
            batch: 2.min(concurrency),
            delay: Duration::from_millis(COLD_MS),
            history: None,
        };
        let Some(leader) = lanes.front() else {
            return policy;
        };
        if concurrency <= 1 || lanes.len() < 2 {
            return policy;
        }
        let mut delay = COLD_MS;
        let mut explore = false;
        let platform = &leader.track.platform;
        // 跨平台混合竞速不污染任一平台的首波样本。平台和音质均来自有限的能力集合。
        if lanes.iter().all(|lane| lane.track.platform == *platform) {
            let key = (platform.clone(), leader.original);
            let mut caches = self.0.caches.lock().unwrap();
            let history = if preview {
                caches.waves.get(&key)
            } else {
                let history = caches.waves.entry(key.clone()).or_default();
                history.rounds = history.rounds.wrapping_add(1);
                Some(&*history)
            };
            if let Some(history) = history {
                delay = history.delay_ms(now_ms());
                explore = history
                    .rounds
                    .wrapping_add(u64::from(preview))
                    .is_multiple_of(EXPLORE_EVERY);
            }
            policy.history = Some(key);
        }
        let healthy = |lane: &Lane| lane.candidate.health == HealthTier::Healthy;
        if throttled {
            policy.initial = 1;
            policy.batch = 1;
            delay = delay.max(COLD_MS);
        } else if healthy(leader) && leader.candidate.recent.reliable() {
            policy.initial = 1;
            delay = delay.clamp(100, 150);
        } else if lanes
            .iter()
            .take(2)
            .all(|l| !healthy(l) || l.candidate.recent.unstable())
        {
            policy.initial = concurrency.min(3);
            delay = 100;
        } else if lanes
            .iter()
            .take(2)
            .any(|l| l.candidate.recent.ewma_ms > 500)
        {
            delay = delay.min(150);
        }
        if explore && !throttled && healthy(leader) {
            // 保留排名第一的主力，第二路轮到最久没有请求过的健康实例。
            if let Some((index, _)) = lanes
                .iter()
                .enumerate()
                .skip(1)
                .filter(|(_, l)| healthy(l) && l.candidate.recent.active == 0)
                .min_by_key(|(_, l)| l.candidate.recent.last_start)
            {
                lanes.swap(1, index);
                policy.initial = policy.initial.max(2);
            }
        }
        policy.delay = Duration::from_millis(delay);
        policy
    }

    pub(super) fn prefetch_wait(
        &self,
        track: &lxsc_proto::Track,
        quality: Quality,
        concurrency: usize,
    ) -> Duration {
        let lanes = self.lanes(
            std::slice::from_ref(track),
            quality,
            self.0.settings.snapshot().source_selection,
            lxsc_proto::SourceRole::Normal,
        );
        if concurrency < 2
            || lanes
                .iter()
                .filter(|l| {
                    l.candidate.health == HealthTier::Healthy
                        && self
                            .0
                            .sources
                            .pause(&l.candidate, &track.platform)
                            .is_none()
                })
                .take(2)
                .count()
                < 2
        {
            return Duration::from_secs(1);
        }
        let caches = self.0.caches.lock().unwrap();
        let ms = caches
            .waves
            .get(&(track.platform.clone(), quality))
            .map_or(COLD_MS, |h| h.delay_ms(now_ms()));
        Duration::from_millis(ms)
    }
}

impl Policy {
    /// 在途健康源受保护，只在未使用的健康候选仍可补位时才允许替换。
    pub fn stall(&self, lane: &Lane) -> Duration {
        let recent = lane.candidate.recent;
        let typical = recent.ewma_ms.max(recent.p90_ms);
        Duration::from_millis((typical * 2).clamp(500, 1800)).max(self.delay * 2)
    }
}

pub(super) fn holds_back(next: HealthTier, healthy_active: bool, explore: bool) -> bool {
    !explore && healthy_active && next != HealthTier::Healthy
}

pub(super) fn quality_wait(available: Quality, higher: &Lane) -> Duration {
    let recent = higher.candidate.recent;
    if higher.candidate.health != HealthTier::Healthy
        || recent.unstable()
        || (recent.successes >= 4 && recent.full_quality * 4 < recent.successes)
    {
        return Duration::from_millis(75);
    }
    let (min, max) = if available.rank() >= Quality::Flac.rank() {
        (150, 300)
    } else {
        (300, 500)
    };
    let wait = if recent.p90_ms == 0 {
        max
    } else {
        (recent.p90_ms + 50).clamp(min, max)
    };
    Duration::from_millis(wait)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 首波耗时百分位有样本门槛时效和上下限() {
        let mut history = WaveHistory::default();
        for _ in 0..3 {
            history.record(1000, Duration::from_millis(45));
        }
        assert_eq!(history.delay_ms(1000), 250);
        history.record(1000, Duration::from_millis(45));
        assert_eq!(history.delay_ms(1000), 100);
        for ms in [120, 140, 150, 150, 250, 900] {
            history.record(1000, Duration::from_millis(ms));
        }
        assert_eq!(history.delay_ms(1000), 260);
        history.record(1000, Duration::from_millis(1500));
        assert_eq!(history.delay_ms(1000), 500);
        assert_eq!(history.delay_ms(1000 + HISTORY_TTL), 250);
        for _ in 0..32 {
            history.record(2000, Duration::from_millis(175));
        }
        assert_eq!(history.first.len(), 32);
        assert_eq!(history.delay_ms(2000), 185);
    }
}
