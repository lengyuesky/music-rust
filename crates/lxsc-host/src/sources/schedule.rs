//! 音源×平台×动作的衰减评分、固定失败批次、分层断路与半开自愈。

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use serde::{Deserialize, Serialize};

pub(crate) const SAMPLE_WINDOW: usize = 32;
pub(crate) const SAMPLE_TTL: i64 = 7 * 24 * 60 * 60 * 1000;
const HALF_LIFE_MS: i64 = 12 * 60 * 60 * 1000;
const PRIOR_WEIGHT: f64 = 1.0;
pub(crate) const FAIL_GRACE: i64 = 5000;
pub(crate) const BASE_COOLDOWN: i64 = 30_000;
pub(crate) const MAX_COOLDOWN: i64 = 30 * 60 * 1000;
pub(crate) const QUARANTINE_MAX: i64 = 6 * 60 * 60 * 1000;
const QUARANTINE_DELAYS: [i64; 5] = [300_000, 900_000, 2_700_000, 7_200_000, QUARANTINE_MAX];
const SILENCE_THRESHOLD: u32 = 2;
const RATE_LIMIT_MAX: u64 = 300_000;

type Key = (String, String, String);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum HealthTier {
    #[default]
    Healthy,
    Degraded,
    HalfOpen,
}

/// 暂时限流不能确认失败；隔离到期但探针仍被占用也尚未恢复。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SchedulePause {
    Backoff,
    Quarantined,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Ignore,
    Success,
    StrongFail,
}

#[derive(Clone, Serialize, Deserialize)]
struct Sample {
    at: i64,
    weight: f64,
    ms: i64,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KeyState {
    samples: VecDeque<Sample>,
    consecutive: u32,
    last_fail: i64,
    cooldown: i64,
    retry_until: i64,
    #[serde(default)]
    silent: u32,
    #[serde(default)]
    last_silent: i64,
    #[serde(default)]
    quarantine_steps: u32,
    // retry_until 同时承载限流期限，不能用期限或历史隔离档位推断原因。
    #[serde(default)]
    quarantined: bool,
    #[serde(default)]
    recovered_at: i64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedKey {
    platform: String,
    action: String,
    #[serde(flatten)]
    state: KeyState,
}

#[derive(Serialize, Deserialize)]
struct Persisted {
    version: u32,
    fingerprint: String,
    keys: Vec<PersistedKey>,
}

#[derive(Default)]
pub(crate) struct Scheduler {
    fingerprints: BTreeMap<String, String>,
    states: BTreeMap<Key, KeyState>,
    // 运行态占用不持久化；代次避免取消的旧请求释放新探针。
    probes: BTreeMap<Key, u64>,
    next_probe: u64,
    dirty: BTreeSet<String>,
    // 负载和竞速落败的耗时下界只在本进程生效，不写入成功率和熔断历史。
    live: BTreeMap<Key, Live>,
}

#[derive(Default)]
struct Live {
    active: Arc<AtomicUsize>,
    last_start: i64,
    lower_bound: Option<(i64, f64)>,
}

pub(super) struct LoadGuard(Arc<AtomicUsize>);
impl Drop for LoadGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Recent {
    pub samples: usize,
    pub successes: usize,
    pub ewma_ms: u64,
    pub p90_ms: u64,
    pub last_start: i64,
    pub active: usize,
    pub full_quality: usize,
}

impl Recent {
    pub fn reliable(&self) -> bool {
        self.samples >= 8
            && self.successes == self.samples
            && self.full_quality == self.samples
            && self.p90_ms > 0
            && self.p90_ms <= 150
            && self.ewma_ms <= 150
            && self.active == 0
    }

    pub fn unstable(&self) -> bool {
        self.samples >= 2 && self.successes * 2 <= self.samples
    }

    // 短期分量均以 0 为中性值。用长期分作先验，抑制极少量成功样本造成的抖动。
    pub fn priority(&self, long: f64) -> f64 {
        let ratio = |count: usize, total: usize| {
            if total == 0 {
                0.0
            } else {
                2.0 * count as f64 / total as f64 - 1.0
            }
        };
        let speed = |ms: u64| {
            if ms == 0 {
                0.0
            } else {
                500.0 / (250.0 + ms as f64) - 1.0
            }
        };
        let short = 0.35 * ratio(self.successes, self.samples)
            + 0.30 * speed(self.ewma_ms)
            + 0.15 * speed(self.p90_ms)
            + 0.10 * ratio(self.full_quality, self.successes);
        let weight = self.samples as f64 / (self.samples as f64 + 3.0);
        let penalty = 0.10 * self.active as f64 / (1.0 + self.active as f64);
        // 冷启动时也能让连续输掉竞速的慢源让位，但没有成功就不能获得速度加分。
        let cold = if self.successes == 0 {
            0.30 * speed(self.ewma_ms).min(0.0)
        } else {
            0.0
        };
        long * (1.0 - weight) + short * weight - penalty + cold
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScheduleStatus {
    pub platform: String,
    pub action: String,
    pub score: f64,
    pub samples: usize,
    pub success: usize,
    pub failed: usize,
    pub consecutive_failures: u32,
    pub cooling_until: i64,
    pub retry_until: i64,
    pub p50_ms: i64,
    pub p95_ms: i64,
    pub p99_ms: i64,
}

impl KeyState {
    fn prune(&mut self, now: i64) {
        self.samples
            .retain(|s| s.at > 0 && s.at <= now && now - s.at <= SAMPLE_TTL);
        if self.last_fail > 0 && (self.last_fail > now || now - self.last_fail > SAMPLE_TTL) {
            self.consecutive = 0;
            self.last_fail = 0;
            self.cooldown = 0;
        }
    }

    fn decay(sample: &Sample, now: i64) -> f64 {
        0.5_f64.powf(now.saturating_sub(sample.at).max(0) as f64 / HALF_LIFE_MS as f64)
    }

    fn score(&self, now: i64) -> f64 {
        let mut weight = PRIOR_WEIGHT;
        let mut total = 0.0;
        let mut latency_weight = 0.0;
        let mut latency_total = 0.0;
        for sample in &self.samples {
            let decay = Self::decay(sample, now);
            weight += decay;
            total += sample.weight * decay;
            if sample.weight > 0.0 && sample.ms >= 0 {
                latency_weight += decay;
                latency_total += sample.ms as f64 * decay;
            }
        }
        let latency = if latency_weight > 0.0 {
            (latency_total / latency_weight / 10_000.0).min(0.35)
                // 样本淡出时延迟惩罚也淡出，避免几天前的成功留下永久负分。
                * latency_weight
                / (PRIOR_WEIGHT + latency_weight)
        } else {
            0.0
        };
        (total / weight - latency).clamp(-1.0, 1.0)
    }

    fn health(&self, now: i64) -> HealthTier {
        if self.retry_until > 0 && now >= self.retry_until {
            return HealthTier::HalfOpen;
        }
        // 半开成功后的健康分层使用新基线，但长期评分与诊断仍保留全部七天样本。
        let mut count = 0;
        let mut effective = 0.0;
        let mut successes = 0.0;
        let mut total = 0.0;
        for sample in self.samples.iter().filter(|s| s.at >= self.recovered_at) {
            count += 1;
            let decay = Self::decay(sample, now);
            effective += decay;
            total += sample.weight * decay;
            if sample.weight > 0.0 {
                successes += decay;
            }
        }
        if now < self.retry_until
            || now < self.cooldown
            || (count >= 3
                && effective >= 2.0
                && (successes / effective < 0.35 || total / (PRIOR_WEIGHT + effective) < -0.3))
        {
            HealthTier::Degraded
        } else {
            HealthTier::Healthy
        }
    }

    fn quarantine(&mut self, now: i64) {
        let index = (self.quarantine_steps as usize).min(QUARANTINE_DELAYS.len() - 1);
        self.retry_until = now.saturating_add(QUARANTINE_DELAYS[index]);
        self.quarantined = true;
        self.quarantine_steps = self.quarantine_steps.saturating_add(1).min(5);
    }
}

impl Scheduler {
    pub(crate) fn register(&mut self, id: &str, fingerprint: &str) {
        if self
            .fingerprints
            .get(id)
            .is_some_and(|old| old != fingerprint)
        {
            self.reset(id);
        }
        self.fingerprints
            .insert(id.to_owned(), fingerprint.to_owned());
    }

    pub(crate) fn forget(&mut self, id: &str) {
        self.reset(id);
        self.fingerprints.remove(id);
        self.dirty.remove(id);
    }

    pub(crate) fn reset(&mut self, id: &str) {
        self.live.retain(|(source, _, _), _| source != id);
        self.states.retain(|(source, _, _), _| source != id);
        self.probes.retain(|(source, _, _), _| source != id);
        self.dirty.insert(id.to_owned());
    }

    fn current(&self, id: &str, fingerprint: &str) -> bool {
        self.fingerprints
            .get(id)
            .is_some_and(|old| old == fingerprint)
    }

    pub(crate) fn pause(
        &self,
        id: &str,
        platform: &str,
        action: &str,
        now: i64,
    ) -> Option<SchedulePause> {
        let key = (id.into(), platform.into(), action.into());
        let state = self.states.get(&key)?;
        (now < state.retry_until || self.probes.contains_key(&key)).then_some(
            if state.quarantined {
                SchedulePause::Quarantined
            } else {
                SchedulePause::Backoff
            },
        )
    }

    #[cfg(test)]
    pub(crate) fn can_call(&self, id: &str, platform: &str, action: &str, now: i64) -> bool {
        self.pause(id, platform, action, now).is_none()
    }

    /// 仅半开请求需要互斥；健康请求保持原有并发能力。
    pub(crate) fn acquire(
        &mut self,
        id: &str,
        platform: &str,
        action: &str,
        now: i64,
    ) -> Result<Option<u64>, SchedulePause> {
        if let Some(pause) = self.pause(id, platform, action, now) {
            return Err(pause);
        }
        let key = (id.into(), platform.into(), action.into());
        if self.states.get(&key).is_some_and(|s| s.retry_until > 0) {
            self.next_probe = self.next_probe.wrapping_add(1);
            let token = self.next_probe;
            self.probes.insert(key, token);
            Ok(Some(token))
        } else {
            Ok(None)
        }
    }

    pub(crate) fn release(&mut self, id: &str, platform: &str, action: &str, token: u64) {
        let key = (id.into(), platform.into(), action.into());
        if self.probes.get(&key) == Some(&token) {
            self.probes.remove(&key);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn backoff(
        &mut self,
        id: &str,
        platform: &str,
        action: &str,
        fingerprint: &str,
        delay: u64,
        now: i64,
    ) {
        if !self.current(id, fingerprint) {
            return;
        }
        let state = self
            .states
            .entry((id.into(), platform.into(), action.into()))
            .or_default();
        state.retry_until = state
            .retry_until
            .max(now.saturating_add(delay.clamp(1000, RATE_LIMIT_MAX) as i64));
        self.dirty.insert(id.into());
    }

    pub(crate) fn heard(
        &mut self,
        id: &str,
        platform: &str,
        action: &str,
        fingerprint: &str,
        responded: bool,
        now: i64,
    ) {
        if !self.current(id, fingerprint) {
            return;
        }
        let state = self
            .states
            .entry((id.into(), platform.into(), action.into()))
            .or_default();
        if responded {
            state.silent = 0;
            state.last_silent = 0;
        } else if state.last_silent == 0 || now - state.last_silent >= FAIL_GRACE {
            state.silent = state.silent.saturating_add(1);
            state.last_silent = now;
            if state.silent >= SILENCE_THRESHOLD && now >= state.retry_until {
                state.quarantine(now);
            }
        }
        self.dirty.insert(id.into());
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record(
        &mut self,
        id: &str,
        platform: &str,
        action: &str,
        fingerprint: &str,
        outcome: Outcome,
        downgraded: bool,
        ms: i64,
        now: i64,
    ) {
        if outcome == Outcome::Ignore || !self.current(id, fingerprint) {
            return;
        }
        let key = (id.into(), platform.into(), action.into());
        let probing = self.probes.contains_key(&key);
        let state = self.states.entry(key).or_default();
        state.prune(now);
        // 探测中的 429 可能已延长 retry_until，仍须按已占用的半开试探结算。
        let half_open = probing || (state.retry_until > 0 && now >= state.retry_until);
        let mut sample = Sample {
            at: now,
            weight: 1.0,
            ms,
        };
        if outcome == Outcome::Success {
            if let Some(live) = self
                .live
                .get_mut(&(id.into(), platform.into(), action.into()))
            {
                live.lower_bound = None;
            }
            if half_open {
                state.recovered_at = now;
            }
            state.consecutive = 0;
            state.last_fail = 0;
            state.cooldown = 0;
            state.retry_until = 0;
            state.quarantine_steps = 0;
            state.quarantined = false;
            state.silent = 0;
            state.last_silent = 0;
            if downgraded {
                sample.weight = 0.85;
            }
        } else {
            if half_open || state.last_fail == 0 || now - state.last_fail >= FAIL_GRACE {
                state.consecutive = state.consecutive.saturating_add(1);
                state.last_fail = now;
                if state.consecutive >= 2 {
                    state.cooldown = now.saturating_add(
                        (BASE_COOLDOWN << (state.consecutive - 2).min(20)).min(MAX_COOLDOWN),
                    );
                }
                if half_open || (state.consecutive >= 4 && now >= state.retry_until) {
                    state.quarantine(now);
                }
            }
            sample.weight = -1.0;
            sample.ms = -1;
        }
        state.samples.push_back(sample);
        while state.samples.len() > SAMPLE_WINDOW {
            state.samples.pop_front();
        }
        self.dirty.insert(id.into());
    }

    pub(crate) fn rank(
        &mut self,
        id: &str,
        platform: &str,
        action: &str,
        now: i64,
    ) -> (f64, HealthTier) {
        let Some(state) = self
            .states
            .get_mut(&(id.into(), platform.into(), action.into()))
        else {
            return (0.0, HealthTier::Healthy);
        };
        state.prune(now);
        (state.score(now), state.health(now))
    }

    pub(super) fn start(&mut self, id: &str, platform: &str, now: i64) -> LoadGuard {
        let live = self
            .live
            .entry((id.into(), platform.into(), "musicUrl".into()))
            .or_default();
        live.last_start = now;
        live.active.fetch_add(1, Ordering::Relaxed);
        LoadGuard(live.active.clone())
    }

    pub(super) fn outpaced(
        &mut self,
        id: &str,
        platform: &str,
        fingerprint: &str,
        ms: u64,
        now: i64,
    ) {
        if !self.current(id, fingerprint) {
            return;
        }
        let key = (id.into(), platform.into(), "musicUrl".into());
        let recent = self.recent(id, platform, now);
        // 只上调估计值，不能把提前取消当成一次快速成功。
        if ms > recent.ewma_ms
            && let Some(live) = self.live.get_mut(&key)
        {
            let estimate = if recent.ewma_ms == 0 {
                ms as f64
            } else {
                0.7 * recent.ewma_ms as f64 + 0.3 * ms as f64
            };
            live.lower_bound = Some((now, estimate));
        }
    }

    pub(super) fn recent(&self, id: &str, platform: &str, now: i64) -> Recent {
        let key = (id.into(), platform.into(), "musicUrl".into());
        let mut recent = Recent::default();
        if let Some(state) = self.states.get(&key) {
            let mut times = Vec::new();
            let mut ewma = None;
            let since = state.recovered_at.max(now.saturating_sub(30 * 60_000));
            for sample in state
                .samples
                .iter()
                .rev()
                .take(12)
                .rev()
                .filter(|s| s.at >= since && s.at <= now)
            {
                recent.samples += 1;
                recent.last_start = recent.last_start.max(sample.at);
                if sample.weight > 0.0 {
                    recent.successes += 1;
                    recent.full_quality += usize::from(sample.weight >= 1.0);
                    if sample.ms >= 0 {
                        let ms = sample.ms.max(1) as u64;
                        times.push(ms);
                        ewma = Some(0.7 * ewma.unwrap_or(ms as f64) + 0.3 * ms as f64);
                    }
                }
            }
            if !times.is_empty() {
                times.sort_unstable();
                recent.p90_ms = times[(times.len() * 9).div_ceil(10) - 1];
                recent.ewma_ms = ewma.unwrap_or_default().round() as u64;
            }
        }
        if let Some(live) = self.live.get(&key) {
            recent.active = live.active.load(Ordering::Relaxed);
            recent.last_start = recent.last_start.max(live.last_start);
            if let Some((at, bound)) = live.lower_bound
                && (0..120_000).contains(&(now - at))
            {
                recent.ewma_ms = recent.ewma_ms.max(bound.round() as u64);
            }
        }
        recent
    }

    pub(crate) fn snapshot(&mut self, id: &str, now: i64) -> Vec<ScheduleStatus> {
        self.states
            .iter_mut()
            .filter(|((source, _, _), _)| source == id)
            .map(|((_, platform, action), state)| {
                state.prune(now);
                let mut times: Vec<_> = state
                    .samples
                    .iter()
                    .filter(|s| s.weight > 0.0 && s.ms >= 0)
                    .map(|s| s.ms)
                    .collect();
                times.sort_unstable();
                let percentile = |p: usize| {
                    times
                        .get((times.len() * p).div_ceil(100).saturating_sub(1))
                        .copied()
                        .unwrap_or(0)
                };
                ScheduleStatus {
                    platform: platform.clone(),
                    action: action.clone(),
                    score: state.score(now),
                    samples: state.samples.len(),
                    success: state.samples.iter().filter(|s| s.weight > 0.0).count(),
                    failed: state.samples.iter().filter(|s| s.weight < 0.0).count(),
                    consecutive_failures: state.consecutive,
                    cooling_until: state.cooldown,
                    retry_until: state.retry_until,
                    p50_ms: percentile(50),
                    p95_ms: percentile(95),
                    p99_ms: percentile(99),
                }
            })
            .collect()
    }

    /// 外来/损坏持久化数据不进入运行态；旧指纹的反馈直接丢弃。
    pub(crate) fn restore(&mut self, id: &str, raw: &str, now: i64) -> bool {
        if raw.len() > 256 * 1024 {
            return false;
        }
        let Ok(saved) = serde_json::from_str::<Persisted>(raw) else {
            return false;
        };
        if saved.version != 1 || !self.current(id, &saved.fingerprint) || saved.keys.len() > 128 {
            return false;
        }
        if saved.keys.iter().any(|k| {
            !lxsc_proto::validate_platform_id(&k.platform)
                || !["musicUrl", "media", "lyric", "pic"].contains(&k.action.as_str())
                || k.state.samples.len() > SAMPLE_WINDOW
                || k.state.consecutive > 1 << 20
                || k.state.samples.iter().any(|s| {
                    !s.weight.is_finite()
                        || !(-1.0..=1.0).contains(&s.weight)
                        || !(-1..=86_400_000).contains(&s.ms)
                        || s.at <= 0
                })
        }) {
            return false;
        }
        for mut key in saved.keys {
            key.state.prune(now);
            key.state.cooldown = key
                .state
                .cooldown
                .clamp(0, now.saturating_add(MAX_COOLDOWN));
            key.state.retry_until = key
                .state
                .retry_until
                .clamp(0, now.saturating_add(QUARANTINE_MAX));
            key.state.quarantine_steps = key.state.quarantine_steps.min(5);
            key.state.recovered_at = key.state.recovered_at.clamp(0, now);
            if key.state.retry_until > 0 {
                key.state.quarantine_steps = key.state.quarantine_steps.max(1);
            }
            self.states
                .insert((id.into(), key.platform, key.action), key.state);
        }
        true
    }

    pub(crate) fn drain_dirty(&mut self, now: i64) -> Vec<(String, String, Option<String>)> {
        let ids = std::mem::take(&mut self.dirty);
        ids.into_iter()
            .filter_map(|id| {
                let fingerprint = self.fingerprints.get(&id)?.clone();
                let keys = self
                    .states
                    .iter_mut()
                    .filter(|((source, _, _), _)| source == &id)
                    .map(|((_, platform, action), state)| {
                        state.prune(now);
                        PersistedKey {
                            platform: platform.clone(),
                            action: action.clone(),
                            state: state.clone(),
                        }
                    })
                    .collect::<Vec<_>>();
                if keys.is_empty() {
                    return Some((id, fingerprint, None));
                }
                let raw = serde_json::to_string(&Persisted {
                    version: 1,
                    fingerprint: fingerprint.clone(),
                    keys,
                })
                .expect("有界且已校验的调度数据可序列化");
                Some((id, fingerprint, Some(raw)))
            })
            .collect()
    }

    pub(crate) fn retry_persist(&mut self, id: String) {
        self.dirty.insert(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scheduler() -> Scheduler {
        let mut s = Scheduler::default();
        s.register("src", "a");
        s
    }
    fn record(s: &mut Scheduler, platform: &str, ok: bool, now: i64) {
        s.record(
            "src",
            platform,
            "musicUrl",
            "a",
            if ok {
                Outcome::Success
            } else {
                Outcome::StrongFail
            },
            false,
            400,
            now,
        );
    }

    #[test]
    fn 短期评分响应变慢与在途负载且重置不被旧请求干扰() {
        let mut s = scheduler();
        for _ in 0..12 {
            s.record(
                "src",
                "tx",
                "musicUrl",
                "a",
                Outcome::Success,
                false,
                100,
                1000,
            );
            s.record(
                "src",
                "wy",
                "musicUrl",
                "a",
                Outcome::Success,
                false,
                200,
                1000,
            );
        }
        let priority = |s: &mut Scheduler, platform: &str| {
            let long = s.rank("src", platform, "musicUrl", 1001).0;
            s.recent("src", platform, 1001).priority(long)
        };
        let good = priority(&mut s, "tx");
        assert!(good > priority(&mut s, "wy"));
        assert!(s.recent("src", "tx", 1001).reliable());
        let guard = s.start("src", "tx", 1001);
        assert!(priority(&mut s, "tx") < good);
        assert!(!s.recent("src", "tx", 1001).reliable());
        drop(guard);
        assert_eq!(priority(&mut s, "tx"), good);
        for _ in 0..3 {
            s.record(
                "src",
                "tx",
                "musicUrl",
                "a",
                Outcome::Success,
                false,
                1500,
                1001,
            );
        }
        assert!(priority(&mut s, "tx") < priority(&mut s, "wy"));
        assert_eq!(s.recent("src", "tx", 1001).ewma_ms, 1020);
        let old = s.start("src", "tx", 1001);
        s.reset("src");
        let _new = s.start("src", "tx", 1002);
        drop(old);
        assert_eq!(s.recent("src", "tx", 1002).active, 1);
    }

    #[test]
    fn 竞速取消只临时提高耗时估计不改变成功率或熔断() {
        let mut s = scheduler();
        let _guard = s.start("src", "tx", 1000);
        s.outpaced("src", "tx", "old", 2000, 1010);
        assert_eq!(s.recent("src", "tx", 1010).ewma_ms, 0);
        s.outpaced("src", "tx", "a", 850, 1850);
        drop(_guard);
        let recent = s.recent("src", "tx", 1850);
        assert_eq!(recent.ewma_ms, 850);
        assert!(recent.priority(0.0) < 0.0);
        assert!(s.snapshot("src", 1850).is_empty());
        assert_eq!(s.recent("src", "tx", 121_850).ewma_ms, 0);
        record(&mut s, "tx", true, 122_000);
        s.outpaced("src", "tx", "a", 10, 122_010);
        assert_eq!(s.recent("src", "tx", 122_010).ewma_ms, 400);
        s.outpaced("src", "tx", "a", 1400, 123_400);
        assert_eq!(s.recent("src", "tx", 123_400).ewma_ms, 700);
        let status = s.snapshot("src", 123_400).remove(0);
        assert_eq!((status.samples, status.failed, status.p50_ms), (1, 0, 400));
    }

    #[test]
    fn 十二小时半衰期十分钟不失忆七天才过期() {
        let mut s = scheduler();
        let now = 1000;
        record(&mut s, "tx", false, now);
        let initial = s.rank("src", "tx", "musicUrl", now).0;
        assert!((initial + 0.5).abs() < 1e-8);
        let ten_minutes = s.rank("src", "tx", "musicUrl", now + 600_000).0;
        assert!(ten_minutes < -0.49);
        assert_eq!(s.snapshot("src", now + 600_000)[0].consecutive_failures, 1);
        let half = s.rank("src", "tx", "musicUrl", now + HALF_LIFE_MS).0;
        assert!((half + 1.0 / 3.0).abs() < 1e-8);
        assert!(s.rank("src", "tx", "musicUrl", now + 3 * 86_400_000).0 < 0.0);
        assert_eq!(s.snapshot("src", now + SAMPLE_TTL)[0].samples, 1);
        let status = s.snapshot("src", now + SAMPLE_TTL + 1).remove(0);
        assert_eq!(status.samples, 0);
        assert_eq!(status.consecutive_failures, 0);
        assert_eq!(status.score, 0.0);
    }

    #[test]
    fn 弱先验与衰减加权延迟降档惩罚有界() {
        let mut s = scheduler();
        let now = 1000;
        assert_eq!(s.rank("src", "tx", "musicUrl", now).0, 0.0);
        for _ in 0..20 {
            s.record(
                "src",
                "tx",
                "musicUrl",
                "a",
                Outcome::Success,
                false,
                400,
                now,
            );
            s.record(
                "src",
                "kw",
                "musicUrl",
                "a",
                Outcome::Success,
                false,
                3500,
                now,
            );
            s.record(
                "src",
                "wy",
                "musicUrl",
                "a",
                Outcome::Success,
                true,
                400,
                now,
            );
        }
        let fast = s.rank("src", "tx", "musicUrl", now).0;
        let slow = s.rank("src", "kw", "musicUrl", now).0;
        let downgraded = s.rank("src", "wy", "musicUrl", now).0;
        assert!(fast - slow > 0.25);
        assert!(fast - downgraded > 0.14);
        record(&mut s, "tx", false, now + FAIL_GRACE);
        assert!(s.rank("src", "tx", "musicUrl", now + FAIL_GRACE).0 > 0.8);
        assert!(s.rank("src", "tx", "musicUrl", now + HALF_LIFE_MS).0 < fast);
        for n in 0..3 {
            record(&mut s, "tx", false, now + (n + 2) * FAIL_GRACE);
        }
        assert!(s.rank("src", "tx", "musicUrl", now + 4 * FAIL_GRACE).0 < 0.7);
        assert!(s.recent("src", "kw", now).p90_ms > s.recent("src", "wy", now).p90_ms);
    }

    #[test]
    fn 连败软冷却上限三十分钟且固定批次不滑动() {
        let mut s = scheduler();
        let mut now = 1000;
        record(&mut s, "tx", false, now);
        for offset in [1000, 2000, 4999] {
            record(&mut s, "tx", false, now + offset);
        }
        assert_eq!(s.snapshot("src", now + 4999)[0].consecutive_failures, 1);
        now += FAIL_GRACE;
        for n in 2..=12 {
            record(&mut s, "tx", false, now);
            let item = s.snapshot("src", now).remove(0);
            assert_eq!(item.consecutive_failures, n);
            assert_eq!(
                item.cooling_until - now,
                (BASE_COOLDOWN << (n - 2)).min(MAX_COOLDOWN)
            );
            now += FAIL_GRACE;
        }
        for _ in 0..100 {
            record(&mut s, "tx", false, now);
        }
        assert_eq!(s.snapshot("src", now)[0].samples, SAMPLE_WINDOW);
    }

    #[test]
    fn 冷却到期近期低成功率仍降级且失败记忆不受最近成功时间干扰() {
        let mut s = scheduler();
        for n in 0..3 {
            record(&mut s, "tx", false, 1000 + n * FAIL_GRACE);
        }
        assert_eq!(
            s.rank("src", "tx", "musicUrl", 100_000).1,
            HealthTier::Degraded
        );
        let state = s
            .states
            .get_mut(&("src".into(), "tx".into(), "musicUrl".into()))
            .unwrap();
        state.samples.push_back(Sample {
            at: SAMPLE_TTL + 2000,
            weight: -1.0,
            ms: -1,
        });
        assert_eq!(
            s.snapshot("src", SAMPLE_TTL + 12_000)[0].consecutive_failures,
            0
        );
    }

    #[test]
    fn 四次硬熔断与半开失败立即升档且平台动作隔离() {
        let mut s = scheduler();
        let mut now = 1000;
        for n in 0..4 {
            now = 1000 + n * FAIL_GRACE;
            record(&mut s, "tx", false, now);
        }
        assert_eq!(s.snapshot("src", now)[0].retry_until - now, 300_000);
        assert!(!s.can_call("src", "tx", "musicUrl", now));
        assert!(s.can_call("src", "kw", "musicUrl", now));
        assert!(s.can_call("src", "tx", "lyric", now));
        for delay in [
            900_000,
            2_700_000,
            7_200_000,
            QUARANTINE_MAX,
            QUARANTINE_MAX,
        ] {
            now = s.snapshot("src", now)[0].retry_until;
            assert_eq!(s.rank("src", "tx", "musicUrl", now).1, HealthTier::HalfOpen);
            let token = s.acquire("src", "tx", "musicUrl", now).unwrap().unwrap();
            assert!(s.acquire("src", "tx", "musicUrl", now).is_err());
            record(&mut s, "tx", false, now);
            s.release("src", "tx", "musicUrl", token);
            assert_eq!(s.snapshot("src", now)[0].retry_until - now, delay);
        }
    }

    #[test]
    fn 半开成功立即恢复且取消释放不会误放新探针() {
        let mut s = scheduler();
        // 短 Retry-After 到期后失败仍必须绕过 FAIL_GRACE。
        record(&mut s, "tx", false, 1000);
        s.backoff("src", "tx", "musicUrl", "a", 1000, 1000);
        let token = s.acquire("src", "tx", "musicUrl", 2000).unwrap().unwrap();
        s.release("src", "tx", "musicUrl", token);
        let new = s.acquire("src", "tx", "musicUrl", 2000).unwrap().unwrap();
        s.release("src", "tx", "musicUrl", token);
        assert!(s.acquire("src", "tx", "musicUrl", 2000).is_err());
        record(&mut s, "tx", false, 2000);
        s.release("src", "tx", "musicUrl", new);
        assert_eq!(s.snapshot("src", 2000)[0].consecutive_failures, 2);
        let now = s.snapshot("src", 2000)[0].retry_until;
        let token = s.acquire("src", "tx", "musicUrl", now).unwrap().unwrap();
        record(&mut s, "tx", true, now);
        s.release("src", "tx", "musicUrl", token);
        let status = s.snapshot("src", now).remove(0);
        assert_eq!(
            (
                status.consecutive_failures,
                status.cooling_until,
                status.retry_until
            ),
            (0, 0, 0)
        );
        assert_eq!(s.rank("src", "tx", "musicUrl", now).1, HealthTier::Healthy);
        let state = s.states.values().next().unwrap();
        assert_eq!((state.silent, state.quarantine_steps), (0, 0));
        assert!(s.acquire("src", "tx", "musicUrl", now).unwrap().is_none());
    }

    #[test]
    fn 限流遵循五分钟上限静默合并且取链回应不提前恢复() {
        let mut s = scheduler();
        s.backoff("src", "wy", "musicUrl", "a", 9_999_999, 1000);
        assert!(!s.can_call("src", "wy", "musicUrl", 300_999));
        assert!(s.can_call("src", "wy", "musicUrl", 301_000));
        s.reset("src");
        s.heard("src", "wy", "musicUrl", "a", false, 1000);
        s.heard("src", "wy", "musicUrl", "a", false, 2000);
        s.heard("src", "wy", "musicUrl", "a", false, 6000);
        assert_eq!(s.snapshot("src", 6000)[0].retry_until, 306_000);
        s.heard("src", "wy", "musicUrl", "a", true, 7000);
        assert!(!s.can_call("src", "wy", "musicUrl", 7000));
        record(&mut s, "wy", true, 306_000);
        assert!(s.can_call("src", "wy", "musicUrl", 306_000));
    }

    #[test]
    fn 旧版持久化含media兼容且clamp放宽和旧指纹反馈丢弃() {
        let mut s = scheduler();
        let raw = serde_json::json!({"version":1,"fingerprint":"a","keys":[{
            "platform":"tx","action":"musicUrl","samples":[{"at":1000,"weight":-1.0,"ms":-1}],
            "consecutive":4,"lastFail":1000,"cooldown":99_999_999,"retryUntil":99_999_999
        }, {"platform":"tx","action":"media","samples":[],"consecutive":0,"lastFail":0,"cooldown":0,"retryUntil":0}]}).to_string();
        assert!(s.restore("src", &raw, 2000));
        let status = s
            .snapshot("src", 2000)
            .into_iter()
            .find(|s| s.action == "musicUrl")
            .unwrap();
        assert_eq!(status.cooling_until, 2000 + MAX_COOLDOWN);
        assert_eq!(status.retry_until, 2000 + QUARANTINE_MAX);
        s.retry_persist("src".into());
        let saved = s.drain_dirty(2000).pop().unwrap().2.unwrap();
        let mut restored = scheduler();
        assert!(restored.restore("src", &saved, 3000));
        restored.register("src", "b");
        assert!(!restored.restore("src", &raw, 3000));
        record(&mut restored, "tx", false, 3000);
        assert!(restored.snapshot("src", 3000).is_empty());
        let mut fresh = scheduler();
        fresh.record(
            "src",
            "tx",
            "musicUrl",
            "a",
            Outcome::Ignore,
            false,
            1,
            1000,
        );
        assert!(fresh.snapshot("src", 1000).is_empty());
    }

    #[test]
    fn 半开探测限流更新期限不掩盖失败且恢复保留长期样本() {
        let mut s = scheduler();
        for n in 0..4 {
            record(&mut s, "tx", false, 1000 + n * FAIL_GRACE);
        }
        let now = s.snapshot("src", 16_000)[0].retry_until;
        let token = s.acquire("src", "tx", "musicUrl", now).unwrap().unwrap();
        s.backoff("src", "tx", "musicUrl", "a", 123_000, now);
        record(&mut s, "tx", false, now);
        s.release("src", "tx", "musicUrl", token);
        let status = s.snapshot("src", now).remove(0);
        assert_eq!(status.retry_until - now, 900_000);
        assert_eq!(status.consecutive_failures, 5);
        let now = status.retry_until;
        let token = s.acquire("src", "tx", "musicUrl", now).unwrap().unwrap();
        record(&mut s, "tx", true, now);
        s.release("src", "tx", "musicUrl", token);
        let status = s.snapshot("src", now).remove(0);
        assert_eq!((status.samples, status.failed, status.success), (6, 5, 1));
        assert_eq!(s.rank("src", "tx", "musicUrl", now).1, HealthTier::Healthy);
        let raw = s.drain_dirty(now).pop().unwrap().2.unwrap();
        let mut restored = scheduler();
        assert!(restored.restore("src", &raw, now + 1));
        assert_eq!(
            restored.rank("src", "tx", "musicUrl", now + 1).1,
            HealthTier::Healthy
        );
    }

    #[test]
    fn 限流持久化与旧格式缺字段均不误判隔离() {
        let mut s = scheduler();
        s.backoff("src", "wy", "musicUrl", "a", 300_000, 1000);
        let raw = s.drain_dirty(1000).pop().unwrap().2.unwrap();
        let mut restored = scheduler();
        assert!(restored.restore("src", &raw, 2000));
        assert_eq!(
            restored.pause("src", "wy", "musicUrl", 2000),
            Some(SchedulePause::Backoff)
        );
        let mut legacy: serde_json::Value = serde_json::from_str(&raw).unwrap();
        // 旧 restore 曾提升隔离档位；仅凭该档位无法证明真正进入过隔离。
        legacy["keys"][0]["quarantineSteps"] = serde_json::json!(1);
        legacy["keys"][0]
            .as_object_mut()
            .unwrap()
            .remove("quarantined");
        assert!(restored.restore("src", &legacy.to_string(), 2000));
        assert_eq!(
            restored.acquire("src", "wy", "musicUrl", 2000),
            Err(SchedulePause::Backoff)
        );
    }

    #[test]
    fn 隔离标记跨持久化和限流保留直到半开成功() {
        let mut s = scheduler();
        for n in 0..4 {
            record(&mut s, "tx", false, 1000 + n * FAIL_GRACE);
        }
        let raw = s.drain_dirty(16_000).pop().unwrap().2.unwrap();
        let mut restored = scheduler();
        assert!(restored.restore("src", &raw, 17_000));
        assert_eq!(
            restored.pause("src", "tx", "musicUrl", 17_000),
            Some(SchedulePause::Quarantined)
        );
        let now = restored.snapshot("src", 17_000)[0].retry_until;
        let token = restored
            .acquire("src", "tx", "musicUrl", now)
            .unwrap()
            .unwrap();
        assert_eq!(
            restored.acquire("src", "tx", "musicUrl", now),
            Err(SchedulePause::Quarantined)
        );
        restored.backoff("src", "tx", "musicUrl", "a", 1000, now);
        assert_eq!(
            restored.pause("src", "tx", "musicUrl", now),
            Some(SchedulePause::Quarantined)
        );
        record(&mut restored, "tx", true, now);
        restored.release("src", "tx", "musicUrl", token);
        assert_eq!(restored.pause("src", "tx", "musicUrl", now), None);
        assert!(!restored.states.values().next().unwrap().quarantined);
    }

    #[test]
    fn 非法时间样本剔除且诊断百分位和json字段保持兼容() {
        let now = SAMPLE_TTL + 10_000;
        let mut state = KeyState::default();
        for at in [-1, 0, now + 1, now - SAMPLE_TTL - 1, now] {
            state.samples.push_back(Sample {
                at,
                weight: -1.0,
                ms: -1,
            });
        }
        state.prune(now);
        assert_eq!(state.samples.len(), 1);
        let mut s = scheduler();
        for ms in 1..=32 {
            s.record(
                "src",
                "tx",
                "musicUrl",
                "a",
                Outcome::Success,
                false,
                ms * 100,
                now,
            );
        }
        let status = s.snapshot("src", now).remove(0);
        assert_eq!(
            (status.p50_ms, status.p95_ms, status.p99_ms),
            (1600, 3100, 3200)
        );
        let value = serde_json::to_value(status).unwrap();
        let mut fields: Vec<_> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        fields.sort_unstable();
        assert_eq!(
            fields,
            [
                "action",
                "consecutiveFailures",
                "coolingUntil",
                "failed",
                "p50Ms",
                "p95Ms",
                "p99Ms",
                "platform",
                "retryUntil",
                "samples",
                "score",
                "success"
            ]
        );
    }
}
