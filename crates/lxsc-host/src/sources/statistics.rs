//! 有界运行期调用统计：五分钟桶×288（一天），最近 100 条；不保存直链或插件错误原文。

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
    time::Instant,
};

use lxsc_proto::{Quality, Track};
use serde::Serialize;

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CallSummary {
    pub calls: u64,
    pub success: u64,
    pub failed: u64,
    pub cancelled: u64,
    pub downgrades: u64,
    pub attempts: u64,
    pub duration_ms: u64,
    pub average_ms: u64,
    pub max_ms: u64,
    pub errors: BTreeMap<String, u64>,
}
impl CallSummary {
    fn add(&mut self, other: &Self) {
        self.calls += other.calls;
        self.success += other.success;
        self.failed += other.failed;
        self.cancelled += other.cancelled;
        self.downgrades += other.downgrades;
        self.attempts += other.attempts;
        self.duration_ms += other.duration_ms;
        self.max_ms = self.max_ms.max(other.max_ms);
        for (key, count) in &other.errors {
            *self.errors.entry(key.clone()).or_default() += count;
        }
        self.average_ms = self.duration_ms.checked_div(self.calls).unwrap_or(0);
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SourceCall {
    pub at: i64,
    pub platform: String,
    pub action: String,
    pub song: String,
    pub singer: String,
    pub requested_quality: Option<Quality>,
    pub quality: Option<Quality>,
    pub attempts: u32,
    pub duration_ms: u64,
    pub outcome: String,
    pub error_category: Option<String>,
    pub downgraded: bool,
}
#[derive(Serialize)]
pub(crate) struct CallGroup {
    pub platform: String,
    pub action: String,
    #[serde(flatten)]
    pub summary: CallSummary,
}
#[derive(Serialize)]
pub(crate) struct CallPoint {
    pub at: i64,
    #[serde(flatten)]
    pub summary: CallSummary,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CallStatistics {
    pub since: i64,
    pub from: i64,
    pub to: i64,
    pub bucket_minutes: u32,
    pub in_flight: u64,
    pub total: CallSummary,
    pub summary: CallSummary,
    pub groups: Vec<CallGroup>,
    pub trend: Vec<CallPoint>,
    pub recent: Vec<SourceCall>,
}

#[derive(Clone)]
pub(crate) struct Statistics(Arc<Mutex<Stats>>);
struct Stats {
    since: i64,
    in_flight: u64,
    total: CallSummary,
    buckets: BTreeMap<i64, BTreeMap<(String, String), CallSummary>>,
    recent: VecDeque<SourceCall>,
}

pub(crate) struct CallGuard {
    statistics: Statistics,
    call: Option<SourceCall>,
    started: Instant,
}

pub(crate) fn text(value: &str, limit: usize) -> String {
    value
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(limit)
        .collect()
}

impl Statistics {
    pub(crate) fn new(now: i64) -> Self {
        Self(Arc::new(Mutex::new(Stats {
            since: now,
            in_flight: 0,
            total: CallSummary::default(),
            buckets: BTreeMap::new(),
            recent: VecDeque::new(),
        })))
    }
    pub(crate) fn begin(&self, track: &Track, action: &str, quality: Option<Quality>) -> CallGuard {
        self.0.lock().unwrap().in_flight += 1;
        CallGuard {
            statistics: self.clone(),
            started: Instant::now(),
            call: Some(SourceCall {
                at: 0,
                platform: track.platform.clone(),
                action: action.into(),
                song: text(&track.name, 240),
                singer: text(
                    &track
                        .artists
                        .iter()
                        .map(|a| a.name.as_str())
                        .collect::<Vec<_>>()
                        .join("、"),
                    240,
                ),
                requested_quality: quality,
                quality: None,
                attempts: 1,
                duration_ms: 0,
                outcome: "cancelled".into(),
                error_category: Some("cancelled".into()),
                downgraded: false,
            }),
        }
    }
    pub(crate) fn snapshot(&self, now: i64, hours: u32) -> CallStatistics {
        let hours = if hours == 24 { 24 } else { 1 };
        let step = if hours == 24 { 3_600_000 } else { 300_000 };
        let end = now / 300_000 * 300_000 + 300_000;
        let from = end - i64::from(hours) * 3_600_000;
        let s = self.0.lock().unwrap();
        let mut summary = CallSummary::default();
        let mut groups: BTreeMap<(String, String), CallSummary> = BTreeMap::new();
        let mut points: BTreeMap<i64, CallSummary> = BTreeMap::new();
        for (&at, bucket) in s.buckets.range(from..end) {
            for (key, counter) in bucket {
                summary.add(counter);
                groups.entry(key.clone()).or_default().add(counter);
                points
                    .entry((at - from) / step * step + from)
                    .or_default()
                    .add(counter);
            }
        }
        let trend = (0..i64::from(hours) * 3_600_000 / step)
            .map(|i| {
                let at = from + i * step;
                CallPoint {
                    at,
                    summary: points.remove(&at).unwrap_or_default(),
                }
            })
            .collect();
        CallStatistics {
            since: s.since,
            from,
            to: now,
            bucket_minutes: (step / 60_000) as u32,
            in_flight: s.in_flight,
            total: s.total.clone(),
            summary,
            groups: groups
                .into_iter()
                .map(|((platform, action), summary)| CallGroup {
                    platform,
                    action,
                    summary,
                })
                .collect(),
            trend,
            recent: s
                .recent
                .iter()
                .rev()
                .filter(|c| c.at >= from && c.at <= now)
                .cloned()
                .collect(),
        }
    }
}
impl CallGuard {
    pub(crate) fn retry(&mut self) {
        if let Some(call) = self.call.as_mut() {
            call.attempts = call.attempts.saturating_add(1);
        }
    }
    pub(crate) fn finish(mut self, error: Option<&str>, quality: Option<Quality>) {
        let call = self.call.as_mut().unwrap();
        call.quality = quality;
        call.downgraded = call
            .requested_quality
            .zip(quality)
            .is_some_and(|(a, b)| b.rank() < a.rank());
        call.error_category = error.map(str::to_owned);
        call.outcome = if error.is_none() {
            "success"
        } else if error == Some("cancelled") {
            "cancelled"
        } else {
            "failed"
        }
        .into();
        self.record();
    }
    fn record(&mut self) {
        let Some(mut call) = self.call.take() else {
            return;
        };
        call.at = crate::db::now_ms();
        call.duration_ms = self.started.elapsed().as_millis().min(u64::MAX as u128) as u64;
        let mut counter = CallSummary {
            calls: 1,
            attempts: u64::from(call.attempts),
            duration_ms: call.duration_ms,
            max_ms: call.duration_ms,
            ..CallSummary::default()
        };
        match call.outcome.as_str() {
            "success" => counter.success = 1,
            "cancelled" => counter.cancelled = 1,
            _ => counter.failed = 1,
        }
        if call.downgraded {
            counter.downgrades = 1;
        }
        if let Some(error) = &call.error_category {
            counter.errors.insert(error.clone(), 1);
        }
        let mut s = self.statistics.0.lock().unwrap();
        s.in_flight = s.in_flight.saturating_sub(1);
        s.total.add(&counter);
        let at = call.at / 300_000 * 300_000;
        s.buckets
            .entry(at)
            .or_default()
            .entry((call.platform.clone(), call.action.clone()))
            .or_default()
            .add(&counter);
        while s.buckets.len() > 288 {
            s.buckets.pop_first();
        }
        s.recent.push_back(call);
        while s.recent.len() > 100 {
            s.recent.pop_front();
        }
    }
}
impl Drop for CallGuard {
    fn drop(&mut self) {
        self.record();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn 汇总不受明细百条上限影响且取消清除在途计数() {
        let stats = Statistics::new(crate::db::now_ms());
        let track:Track=serde_json::from_value(serde_json::json!({"platform":"wy","key":"a","name":"测试","artists":[{"name":"测试"}],"album":null,"durationMs":0,"cover":null,"qualities":[],"extra":{}})).unwrap();
        for _ in 0..150 {
            stats
                .begin(&track, "musicUrl", Some(Quality::Flac))
                .finish(None, Some(Quality::K320));
        }
        drop(stats.begin(&track, "lyric", None));
        let snapshot = stats.snapshot(crate::db::now_ms(), 24);
        assert_eq!(snapshot.in_flight, 0);
        assert_eq!(snapshot.recent.len(), 100);
        assert_eq!(snapshot.total.calls, 151);
        assert_eq!(snapshot.total.downgrades, 150);
        assert_eq!(snapshot.total.cancelled, 1);
        assert_eq!(snapshot.trend.len(), 24);
    }
}
