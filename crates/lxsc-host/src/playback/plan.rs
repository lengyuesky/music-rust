//! 调度预览：用正式取链的候选、暂停判断和启动参数，推演“前面的一直没有结果”时谁先谁后。

use std::time::Duration;

use lxsc_proto::{Quality, SourceRole, Track};
use serde::Serialize;

use super::{
    Playback,
    selection::{Lane, hedge_delay, holds_back, launch_batch},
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
    /// 相对首波的启动时间；None 表示并发已满，要等前面的失败才补位。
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

/// 与 race 的启动循环一致：每批最多 launch_batch 个，首批不抢跑降级源，直到占满并发。
fn start_times(health: &[HealthTier], concurrency: usize, hedge: Duration) -> Vec<Option<u64>> {
    let mut starts = vec![None; health.len()];
    let limit = concurrency.max(1).min(health.len());
    let (mut next, mut wave) = (0, 0);
    while next < limit {
        for _ in 0..launch_batch(concurrency.max(1)) {
            let healthy_active = health[..next].contains(&HealthTier::Healthy);
            if next == limit || holds_back(health[next], healthy_active, wave > 0) {
                break;
            }
            starts[next] = Some(wave * hedge.as_millis() as u64);
            next += 1;
        }
        wave += 1;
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
        let (mut ready, mut paused) = (Vec::new(), Vec::new());
        for lane in self.lanes(tracks, quality, values.source_selection, SourceRole::Normal) {
            match self.0.sources.pause(&lane.candidate, platform) {
                Some(pause) => paused.push((lane, pause)),
                None => ready.push(lane),
            }
        }
        let concurrency = values.source_concurrency as usize;
        let hedge = hedge_delay(&ready);
        let health: Vec<_> = ready.iter().map(|lane| lane.candidate.health).collect();
        DispatchPlan {
            platform: platform.into(),
            quality,
            selection: values.source_selection,
            concurrency,
            hedge_ms: hedge.as_millis() as u64,
            normal: start_times(&health, concurrency, hedge)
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
        let hedge = Duration::from_millis(400);
        assert_eq!(
            start_times(&[Healthy; 5], 3, hedge),
            [Some(0), Some(0), Some(400), None, None]
        );
        assert_eq!(
            start_times(&[Healthy; 5], 5, hedge),
            [Some(0), Some(0), Some(400), Some(400), Some(800)]
        );
        // 只有一个健康源时首波不带降级源；全部降级时才允许它们直接首发。
        assert_eq!(
            start_times(&[Healthy, Degraded, Degraded], 3, hedge),
            [Some(0), Some(400), Some(400)]
        );
        assert_eq!(start_times(&[Degraded; 2], 3, hedge), [Some(0), Some(0)]);
        assert_eq!(start_times(&[Healthy; 2], 1, hedge), [Some(0), None]);
        assert!(start_times(&[], 3, hedge).is_empty());
    }
}
