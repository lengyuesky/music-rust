//! 有界结论与探测缓存。读取不续期，客户端连续重试不能把失败结论永久保活。

use lxsc_proto::{Quality, Track};
use std::collections::BTreeMap;

use crate::media::probe::{MediaInfo, ProbeError};

pub(super) const EXHAUSTED_TTL: i64 = 30_000;
pub(super) const SUBSTITUTE_TTL: i64 = 30 * 60 * 1000;
pub(super) const HANDOFF_SECONDS: i64 = 5;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Substitute {
    Normal,
    Fallback,
    /// 临时胜出的候选只提示紧随其后的请求检查同档直链，不能据此跳过原平台重新取链。
    CacheOnly,
}

#[derive(Clone)]
pub(super) struct Conclusion {
    pub quality: Quality,
    pub track: Track,
    pub kind: Substitute,
    pub until: i64,
}
pub(super) type ProbeFlight = (
    u64,
    tokio::sync::watch::Receiver<Option<Result<MediaInfo, ProbeError>>>,
);
#[derive(Default)]
pub(super) struct Caches {
    pub redirects: super::redirect::Redirects,
    pub waves: std::collections::HashMap<(String, lxsc_proto::Quality), super::policy::WaveHistory>,
    pub exhausted: BTreeMap<String, (u8, i64)>,
    pub final_failed: BTreeMap<String, (u8, i64)>,
    pub substitutes: BTreeMap<String, Conclusion>,
    pub probes: BTreeMap<String, (i64, Result<MediaInfo, ProbeError>)>,
    pub inflight: BTreeMap<String, ProbeFlight>,
    pub generation: u64,
    pub feedback: BTreeMap<String, bool>,
    pub platform_failures: BTreeMap<String, (u32, i64)>,
    pub platform_stalls: BTreeMap<String, (u32, i64)>,
}
impl Caches {
    pub(super) fn clear(&mut self) {
        let generation = self.generation.wrapping_add(1);
        *self = Self {
            generation,
            ..Self::default()
        };
    }
    pub(super) fn exhausted(&self, key: &str, rank: u8, now: i64) -> bool {
        self.exhausted
            .get(key)
            .is_some_and(|&(known, until)| rank <= known && now < until)
    }
    pub(super) fn final_failed(&self, key: &str, rank: u8, now: i64) -> bool {
        self.final_failed
            .get(key)
            .is_some_and(|&(known, until)| rank <= known && now < until)
    }
    pub(super) fn mark_failed(&mut self, key: String, rank: u8, final_failure: bool, now: i64) {
        let cache = if final_failure {
            &mut self.final_failed
        } else {
            &mut self.exhausted
        };
        if cache
            .get(&key)
            .is_some_and(|&(known, until)| now < until && rank <= known)
        {
            return;
        }
        cache.retain(|_, (_, until)| *until > now);
        if cache.len() >= 2000
            && let Some(old) = cache
                .iter()
                .min_by_key(|(_, (_, until))| *until)
                .map(|(key, _)| key.clone())
        {
            cache.remove(&old);
        }
        cache.insert(key, (rank, now.saturating_add(EXHAUSTED_TTL)));
    }
    pub(super) fn conclusion(&self, key: &str, quality: Quality, now: i64) -> Option<Conclusion> {
        self.substitutes
            .get(key)
            .filter(|c| now < c.until)
            .filter(|c| match c.kind {
                Substitute::CacheOnly => quality == c.quality,
                _ => quality.rank() <= c.quality.rank(),
            })
            .cloned()
    }
    pub(super) fn remember(
        &mut self,
        key: String,
        quality: Quality,
        track: Track,
        kind: Substitute,
        now: i64,
    ) {
        let ttl = match kind {
            Substitute::CacheOnly => HANDOFF_SECONDS * 1000,
            _ => SUBSTITUTE_TTL,
        };
        self.substitutes.retain(|_, c| now < c.until);
        if self.substitutes.len() >= 2000
            && let Some(old) = self
                .substitutes
                .iter()
                .min_by_key(|(_, conclusion)| conclusion.until)
                .map(|(key, _)| key.clone())
        {
            self.substitutes.remove(&old);
        }
        self.substitutes.insert(
            key,
            Conclusion {
                quality,
                track,
                kind,
                until: now.saturating_add(ttl),
            },
        );
    }
    pub(super) fn probe(&self, key: &str, now: i64) -> Option<Result<MediaInfo, ProbeError>> {
        self.probes
            .get(key)
            .filter(|(until, _)| now < *until)
            .map(|(_, value)| value.clone())
    }
    pub(super) fn put_probe(
        &mut self,
        key: String,
        result: Result<MediaInfo, ProbeError>,
        now: i64,
    ) {
        if matches!(
            result,
            Err(ProbeError::Busy | ProbeError::DecoderUnavailable | ProbeError::Timeout)
        ) {
            return;
        }
        self.probes.retain(|_, (until, _)| now < *until);
        if self.probes.len() >= 2000
            && let Some(old) = self
                .probes
                .iter()
                .min_by_key(|(_, (until, _))| *until)
                .map(|(key, _)| key.clone())
        {
            self.probes.remove(&old);
        }
        let ttl = if result.is_ok() { 45_000 } else { 3000 };
        self.probes.insert(key, (now + ttl, result));
    }
    /// 每个取链版本成功最多反馈一次，明确失败可以覆盖成功，反过来不行。
    pub(super) fn feedback(&mut self, key: String, ok: bool) -> bool {
        if self
            .feedback
            .get(&key)
            .is_some_and(|previous| !*previous || ok)
        {
            return false;
        }
        if self.feedback.len() >= 4096
            && let Some(first) = self.feedback.keys().next().cloned()
        {
            self.feedback.remove(&first);
        }
        self.feedback.insert(key, ok);
        true
    }
    pub(super) fn home_result(&mut self, key: String, ok: bool, now: i64) {
        if ok {
            self.platform_stalls.remove(&key);
            self.platform_failures.remove(&key);
        } else {
            let failure = self.platform_failures.entry(key).or_default();
            failure.0 = failure.0.saturating_add(1);
            failure.1 = now;
        }
    }
    pub(super) fn home_timeout(&mut self, key: String, now: i64) {
        let (count, last) = self.platform_stalls.entry(key).or_default();
        *count = if now - *last < 120_000 {
            count.saturating_add(1)
        } else {
            1
        };
        *last = now;
    }
    pub(super) fn home_failing(&self, key: &str, now: i64) -> bool {
        self.platform_failures
            .get(key)
            .is_some_and(|&(count, at)| count >= 3 && now - at < 600_000)
            || self
                .platform_stalls
                .get(key)
                .is_some_and(|&(count, at)| count >= 2 && now - at < 120_000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn 短期重复超时提前换源且成功即恢复() {
        let mut c = Caches::default();
        c.home_timeout("wy".into(), 1000);
        assert!(!c.home_failing("wy", 1000));
        c.home_timeout("wy".into(), 130_000);
        assert!(!c.home_failing("wy", 130_000));
        c.home_timeout("wy".into(), 131_000);
        assert!(c.home_failing("wy", 131_001));
        assert!(!c.home_failing("tx", 131_001));
        assert!(!c.home_failing("wy", 251_000));
        c.home_result("wy".into(), true, 132_000);
        assert!(!c.home_failing("wy", 132_001));
    }
    #[test]
    fn 失败结论在密集重试下固定过期且较高档新结论可更新() {
        let mut c = Caches::default();
        c.mark_failed("a".into(), 3, false, 1000);
        for now in 1001..31_000 {
            assert!(c.exhausted("a", 1, now));
            c.mark_failed("a".into(), 2, false, now);
        }
        assert!(!c.exhausted("a", 3, 31_000));
        assert!(!c.exhausted("a", 4, 2000));
    }
    #[test]
    fn 同一资源明确失败不可被迟到成功覆盖() {
        let mut c = Caches::default();
        assert!(c.feedback("a".into(), true));
        assert!(!c.feedback("a".into(), true));
        assert!(c.feedback("a".into(), false));
        assert!(!c.feedback("a".into(), true));
    }
}
