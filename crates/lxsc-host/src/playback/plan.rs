//! 调度预览：用正式取链的候选、暂停判断和启动参数，推演“前面的一直没有结果”时谁先谁后。

use std::{collections::VecDeque, time::Duration};

use lxsc_proto::{Quality, SourceRole, Track};
use serde::Serialize;

use super::{
    Playback,
    policy::{Policy, holds_back},
    selection::Lane,
};
use crate::{
    db::now_ms,
    settings::SourceSelection,
    sources::{HealthTier, SchedulePause},
};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DispatchPlan {
    pub platform: String,
    pub quality: Quality,
    pub selection: SourceSelection,
    pub concurrency: usize,
    /// 在途音源多久没有结果就启动下一批。
    pub hedge_ms: u64,
    pub normal: Vec<PlannedSource>,
    pub paused: Vec<PlannedSource>,
    pub fallback: Vec<PlannedSource>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlannedSource {
    pub instance_id: String,
    pub name: String,
    /// 假设前序全部卡在取链阶段，None 表示只能等空位。
    pub start_ms: Option<u64>,
    pub state: SourceState,
    pub until: Option<i64>,
    pub success_rate: Option<f64>,
    pub typical_ms: Option<i64>,
    pub samples: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SourceState {
    Healthy,
    Degraded,
    HalfOpen,
    Backoff,
    Quarantined,
}

fn start_times(
    lanes: &[(HealthTier, Duration)],
    concurrency: usize,
    policy: &Policy,
) -> Vec<Option<u64>> {
    let mut starts = vec![None; lanes.len()];
    let mut stalled = Vec::new();
    let mut at = Duration::ZERO;
    let mut budget = policy.initial;
    let mut replace_after = Duration::ZERO;
    for (i, &(health, stall)) in lanes.iter().enumerate() {
        if i >= concurrency {
            if concurrency < 2 || health != HealthTier::Healthy || stalled.is_empty() {
                break;
            }
            let index = stalled
                .iter()
                .enumerate()
                .skip(usize::from(i > concurrency))
                .min_by_key(|(_, t)| **t)
                .unwrap()
                .0;
            at = at.max(replace_after).max(stalled.remove(index));
            replace_after = at + policy.delay;
        } else {
            if budget == 0 || holds_back(health, !stalled.is_empty(), !at.is_zero()) {
                at += policy.delay;
                budget = policy.batch;
            }
            budget -= 1;
        }
        starts[i] = Some(at.as_millis() as u64);
        if health == HealthTier::Healthy {
            stalled.push(at + stall);
        }
    }
    starts
}

impl Playback {
    pub(crate) fn dispatch_plan(&self, platform: &str, quality: Option<Quality>) -> DispatchPlan {
        let values = self.0.settings.snapshot();
        let quality = quality.unwrap_or(values.default_quality);
        // 只用于筛选平台与音质；空音质列表表示不受具体曲目限制。
        let track = Track {
            id: None,
            platform: platform.into(),
            key: "preview".into(),
            name: String::new(),
            artists: vec![],
            album: None,
            duration_ms: 0,
            cover: None,
            qualities: vec![],
            extra: None,
        };
        let tracks = std::slice::from_ref(&track);
        let (mut ready, mut paused) = (VecDeque::new(), Vec::new());
        for lane in self.lanes(tracks, quality, values.source_selection, SourceRole::Normal) {
            match self.0.sources.pause(&lane.candidate, platform) {
                Some(pause) => paused.push((lane, pause)),
                None => ready.push_back(lane),
            }
        }
        let concurrency = values.source_concurrency as usize;
        let throttled = paused
            .iter()
            .any(|(_, pause)| *pause == SchedulePause::Backoff);
        let policy = self.policy(&mut ready, concurrency, throttled, true);
        let lanes: Vec<_> = ready
            .iter()
            .map(|lane| (lane.candidate.health, policy.stall(lane)))
            .collect();
        DispatchPlan {
            platform: platform.into(),
            quality,
            selection: values.source_selection,
            concurrency,
            hedge_ms: policy.delay.as_millis() as u64,
            normal: start_times(&lanes, concurrency, &policy)
                .into_iter()
                .zip(&ready)
                .map(|(start_ms, lane)| PlannedSource {
                    start_ms,
                    ..self.planned(lane, health_state(lane.candidate.health))
                })
                .collect(),
            paused: paused
                .iter()
                .map(|(lane, pause)| {
                    self.planned(
                        lane,
                        match pause {
                            SchedulePause::Backoff => SourceState::Backoff,
                            SchedulePause::Quarantined => SourceState::Quarantined,
                        },
                    )
                })
                .collect(),
            fallback: self
                .fallback_lanes(tracks, quality, values.source_selection)
                .iter()
                .map(|lane| self.planned(lane, SourceState::Healthy))
                .collect(),
        }
    }

    fn planned(&self, lane: &Lane, state: SourceState) -> PlannedSource {
        let candidate = &lane.candidate;
        // 兜底不评分；它曾作为主力时留下的旧样本不能当作现状展示。
        let status = (candidate.role == SourceRole::Normal)
            .then(|| self.0.sources.schedule(&candidate.id).ok())
            .flatten()
            .and_then(|values| {
                values
                    .into_iter()
                    .find(|s| s.platform == lane.track.platform && s.action == "musicUrl")
            });
        let samples = status.as_ref().map_or(0, |s| s.samples);
        PlannedSource {
            instance_id: candidate.id.clone(),
            name: candidate.name.clone(),
            start_ms: None,
            state,
            until: status
                .as_ref()
                .map(|s| s.retry_until)
                .filter(|until| *until > now_ms()),
            success_rate: status
                .as_ref()
                .filter(|s| s.samples > 0)
                .map(|s| s.success as f64 / s.samples as f64),
            typical_ms: status.map(|s| s.p50_ms).filter(|ms| *ms > 0),
            samples,
        }
    }
}

fn health_state(health: HealthTier) -> SourceState {
    match health {
        HealthTier::Healthy => SourceState::Healthy,
        HealthTier::Degraded => SourceState::Degraded,
        HealthTier::HalfOpen => SourceState::HalfOpen,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 启动时间受首波上限并发上限和健康优先约束() {
        use HealthTier::{Degraded, Healthy};
        let policy = Policy {
            initial: 2,
            batch: 2,
            delay: Duration::from_millis(250),
            history: None,
        };
        let predict = |tiers: &[HealthTier], limit| {
            let lanes: Vec<_> = tiers
                .iter()
                .map(|&t| (t, Duration::from_millis(500)))
                .collect();
            start_times(&lanes, limit, &policy)
        };
        assert_eq!(
            predict(&[Healthy; 5], 3),
            [Some(0), Some(0), Some(250), Some(500), Some(750)]
        );
        assert_eq!(
            predict(&[Healthy; 4], 2),
            [Some(0), Some(0), Some(500), Some(1000)]
        );
        assert_eq!(
            predict(&[Healthy; 5], 5),
            [Some(0), Some(0), Some(250), Some(250), Some(500)]
        );
        // 只有一个健康源时首波不带降级源；全部降级时才允许它们直接首发。
        assert_eq!(
            predict(&[Healthy, Degraded, Degraded], 3),
            [Some(0), Some(250), Some(250)]
        );
        assert_eq!(predict(&[Degraded; 2], 3), [Some(0), Some(0)]);
        assert_eq!(predict(&[Healthy; 2], 1), [Some(0), None]);
        assert!(predict(&[], 3).is_empty());
    }
}
