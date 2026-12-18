//! 调度口径沿用 Go：音源×平台×动作的评分，固定失败批次、冷却与取链暂停互不混淆。

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

pub(crate) const SAMPLE_WINDOW: usize = 20;
pub(crate) const SAMPLE_TTL: i64 = 10 * 60 * 1000;
pub(crate) const FAIL_GRACE: i64 = 5000;
pub(crate) const BASE_COOLDOWN: i64 = 30_000;
pub(crate) const MAX_COOLDOWN: i64 = 300_000;
const SILENCE_THRESHOLD: u32 = 2;
const SILENCE_BASE: i64 = 120_000;
const SILENCE_MAX: i64 = 30 * 60 * 1000;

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
    states: BTreeMap<(String, String, String), KeyState>,
    dirty: BTreeSet<String>,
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
        let latest = self.samples.back().map_or(self.last_fail, |s| s.at);
        self.samples
            .retain(|s| s.at > 0 && s.at <= now && now - s.at <= SAMPLE_TTL);
        if latest > 0 && (latest > now || now - latest > SAMPLE_TTL) {
            self.consecutive = 0;
            self.last_fail = 0;
            self.cooldown = 0;
        }
    }

    fn score(&self) -> f64 {
        if self.samples.is_empty() {
            return 0.0;
        }
        let average =
            self.samples.iter().map(|s| s.weight).sum::<f64>() / self.samples.len() as f64;
        let times: Vec<_> = self
            .samples
            .iter()
            .filter(|s| s.weight > 0.0 && s.ms >= 0)
            .collect();
        let latency = if times.is_empty() {
            0.0
        } else {
            times.iter().map(|s| s.ms as f64).sum::<f64>() / times.len() as f64 / 10_000.0
        };
        average - latency.min(0.25)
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
        self.states.retain(|(source, _, _), _| source != id);
        self.dirty.insert(id.to_owned());
    }

    fn current(&self, id: &str, fingerprint: &str) -> bool {
        self.fingerprints
            .get(id)
            .is_some_and(|old| old == fingerprint)
    }

    pub(crate) fn can_call(&self, id: &str, platform: &str, now: i64) -> bool {
        self.states
            .get(&(id.into(), platform.into(), "musicUrl".into()))
            .is_none_or(|s| now >= s.retry_until)
    }

    pub(crate) fn backoff(
        &mut self,
        id: &str,
        platform: &str,
        fingerprint: &str,
        delay: u64,
        now: i64,
    ) {
        if !self.current(id, fingerprint) {
            return;
        }
        let state = self
            .states
            .entry((id.into(), platform.into(), "musicUrl".into()))
            .or_default();
        state.retry_until = state
            .retry_until
            .max(now.saturating_add(delay.clamp(1000, MAX_COOLDOWN as u64) as i64));
        self.dirty.insert(id.into());
    }

    pub(crate) fn heard(
        &mut self,
        id: &str,
        platform: &str,
        fingerprint: &str,
        responded: bool,
        now: i64,
    ) {
        if !self.current(id, fingerprint) {
            return;
        }
        let state = self
            .states
            .entry((id.into(), platform.into(), "musicUrl".into()))
            .or_default();
        if responded {
            state.silent = 0;
            state.last_silent = 0;
        } else if state.last_silent == 0 || now - state.last_silent >= FAIL_GRACE {
            state.silent = state.silent.saturating_add(1);
            state.last_silent = now;
            if state.silent >= SILENCE_THRESHOLD {
                let delay =
                    (SILENCE_BASE << (state.silent - SILENCE_THRESHOLD).min(10)).min(SILENCE_MAX);
                state.retry_until = state.retry_until.max(now.saturating_add(delay));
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
        let state = self
            .states
            .entry((id.into(), platform.into(), action.into()))
            .or_default();
        state.prune(now);
        let mut sample = Sample {
            at: now,
            weight: 1.0,
            ms,
        };
        if outcome == Outcome::Success {
            state.consecutive = 0;
            state.last_fail = 0;
            state.cooldown = 0;
            if downgraded {
                sample.weight = 0.9;
            }
        } else {
            if state.last_fail == 0 || now - state.last_fail >= FAIL_GRACE {
                state.consecutive = state.consecutive.saturating_add(1);
                state.last_fail = now;
                if state.consecutive >= 2 {
                    state.cooldown = now.saturating_add(
                        (BASE_COOLDOWN << (state.consecutive - 2).min(20)).min(MAX_COOLDOWN),
                    );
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

    pub(crate) fn rank(&mut self, id: &str, platform: &str, action: &str, now: i64) -> (f64, bool) {
        let Some(state) = self
            .states
            .get_mut(&(id.into(), platform.into(), action.into()))
        else {
            return (0.0, false);
        };
        state.prune(now);
        (state.score(), now < state.cooldown)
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
                    score: state.score(),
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
                .clamp(0, now.saturating_add(SILENCE_MAX));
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
    #[test]
    fn 评分窗口与冷却翻倍且密集失败不滑动批次起点() {
        let mut s = scheduler();
        let mut now = 1000;
        for n in 1..=7 {
            s.record(
                "src",
                "wy",
                "musicUrl",
                "a",
                Outcome::StrongFail,
                false,
                200,
                now,
            );
            let item = s.snapshot("src", now).pop().unwrap();
            assert_eq!(item.consecutive_failures, n);
            if n >= 2 {
                assert_eq!(
                    item.cooling_until - now,
                    (30_000_i64 << (n - 2)).min(300_000)
                );
            }
            now += 5000;
        }
        for _ in 0..100 {
            s.record(
                "src",
                "wy",
                "musicUrl",
                "a",
                Outcome::StrongFail,
                false,
                0,
                now,
            );
            now += 1000;
        }
        assert_eq!(s.snapshot("src", now)[0].samples, 20);
        s.record(
            "src",
            "wy",
            "musicUrl",
            "a",
            Outcome::Success,
            true,
            1000,
            now,
        );
        assert!(!s.rank("src", "wy", "musicUrl", now).1);
        assert_eq!(
            s.rank("src", "wy", "musicUrl", now + SAMPLE_TTL + 1),
            (0.0, false)
        );
    }
    #[test]
    fn 限流最多五分钟静默独立暂停且恢复回应清零() {
        let mut s = scheduler();
        s.backoff("src", "wy", "a", 9_999_999, 1000);
        assert!(!s.can_call("src", "wy", 300_999));
        assert!(s.can_call("src", "wy", 301_000));
        s.reset("src");
        s.heard("src", "wy", "a", false, 1000);
        s.heard("src", "wy", "a", false, 6000);
        assert_eq!(s.snapshot("src", 6000)[0].retry_until, 126_000);
        s.heard("src", "wy", "a", true, 126_001);
        s.heard("src", "wy", "a", false, 131_001);
        assert!(s.can_call("src", "wy", 131_001));
        for n in 2..=12 {
            s.heard("src", "wy", "a", false, 131_001 + n as i64 * 5000);
        }
        assert_eq!(
            s.snapshot("src", 191_001)[0].retry_until,
            191_001 + SILENCE_MAX
        );
    }
    #[test]
    fn 按内容指纹恢复持久化且旧反馈不会影响新实例() {
        let mut s = scheduler();
        s.record(
            "src",
            "wy",
            "media",
            "a",
            Outcome::StrongFail,
            false,
            -1,
            1000,
        );
        let raw = s.drain_dirty(1000).pop().unwrap().2.unwrap();
        let mut restored = scheduler();
        assert!(restored.restore("src", &raw, 2000));
        restored.register("src", "b");
        assert!(!restored.restore("src", &raw, 2000));
        restored.record(
            "src",
            "wy",
            "media",
            "a",
            Outcome::StrongFail,
            false,
            -1,
            2000,
        );
        assert!(restored.snapshot("src", 2000).is_empty());
    }
    #[test]
    fn 取链成功不能清除媒体失败且忽略完全无痕() {
        let mut s = scheduler();
        for n in 0..2 {
            s.record(
                "src",
                "wy",
                "media",
                "a",
                Outcome::StrongFail,
                false,
                -1,
                1000 + n * 5000,
            );
        }
        s.record(
            "src",
            "wy",
            "musicUrl",
            "a",
            Outcome::Success,
            false,
            10,
            7000,
        );
        s.record("src", "wy", "media", "a", Outcome::Ignore, false, 1, 7000);
        assert!(s.rank("src", "wy", "media", 7000).1);
        let mut fresh = scheduler();
        fresh.record(
            "src",
            "wy",
            "musicUrl",
            "a",
            Outcome::Success,
            false,
            1000,
            1000,
        );
        assert!((fresh.rank("src", "wy", "musicUrl", 1000).0 - 0.9).abs() < 1e-8);
    }
}
