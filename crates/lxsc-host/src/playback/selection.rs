//! 源内降档、源间竞速、跨平台与最终顺序兜底；所有成功都经过同一媒体探测。

use std::{
    collections::{BTreeMap, VecDeque},
    time::Duration,
};

use futures_util::{
    future::BoxFuture,
    stream::{FuturesUnordered, StreamExt},
};
use lxsc_proto::{ErrorCode, Quality, SourceRole, Track, source::SourceAction};
use tokio::time::{Instant, sleep_until};

use super::{
    CROSS_LIMIT, Options, Playback, PlaybackError, QUALITY_GRACE, Selected, work::TraceEvents,
};
use crate::{
    db::{PlaybackEvent, SourceView, now_ms},
    settings::SourceSelection,
    sources::{Candidate, HealthTier, SchedulePause},
};

#[derive(Clone)]
pub(super) struct Lane {
    pub(super) candidate: Candidate,
    pub(super) track: Track,
    pub(super) qualities: VecDeque<Quality>,
    pub(super) original: Quality,
}
#[derive(Clone, Default)]
pub(super) struct Failure {
    pub(super) had_candidate: bool,
    pub(super) inconclusive: bool,
    pub(super) timed_out: bool,
    pub(super) busy: bool,
    pub(super) decoder_unavailable: bool,
}
impl Failure {
    pub(super) fn paused(pause: SchedulePause) -> Self {
        Self {
            had_candidate: true,
            inconclusive: pause == SchedulePause::Backoff,
            ..Default::default()
        }
    }
    fn merge(&mut self, other: Self) {
        self.had_candidate |= other.had_candidate;
        self.inconclusive |= other.inconclusive;
        self.timed_out |= other.timed_out;
        self.busy |= other.busy;
        self.decoder_unavailable |= other.decoder_unavailable;
    }
    fn error(&self) -> PlaybackError {
        if self.decoder_unavailable {
            PlaybackError::unavailable("decoder_unavailable")
        } else if self.busy {
            PlaybackError::busy()
        } else if self.timed_out {
            PlaybackError::unavailable("timeout")
        } else {
            PlaybackError::unavailable(if self.had_candidate {
                "exhausted"
            } else {
                "no_source"
            })
        }
    }
}
pub(super) struct Miss {
    pub(super) failure: Failure,
    pub(super) stop: bool,
    pub(super) refresh: bool,
    pub(super) fatal: Option<PlaybackError>,
}
pub(super) type Attempt = Result<Selected, Miss>;
pub(super) type Raced = Result<Selected, Failure>;

/// 特殊同档只尝试请求本身，然后降到标准音质，不把 Atmos 降成 Master。
pub(super) fn quality_chain(
    requested: Quality,
    declared: &[Quality],
    track: &[Quality],
) -> Vec<Quality> {
    let standard = [
        Quality::Flac24bit,
        Quality::Flac,
        Quality::K320,
        Quality::K192,
        Quality::K128,
    ];
    std::iter::once(requested)
        .chain(standard)
        .filter(|q| q.rank() <= requested.rank())
        .filter(|q| declared.contains(q) && (track.is_empty() || track.contains(q)))
        .fold(Vec::new(), |mut values, q| {
            if !values.contains(&q) {
                values.push(q);
            }
            values
        })
}

impl Playback {
    pub(crate) async fn test_source(
        &self,
        user: i64,
        id: &str,
        track_id: &str,
        quality: Option<Quality>,
    ) -> Result<super::SourceTest, PlaybackError> {
        let quality = quality.unwrap_or(self.0.settings.snapshot().default_quality);
        let events = TraceEvents::default();
        let mut instance_id = None;
        let mut platform = None;
        let mut diagnostic = None;
        let result = tokio::time::timeout(super::PREPARE_LIMIT, async {
            let _permit = self.0.requests.acquire(user).await?;
            let instance = self.0.sources.view(id).map_err(|e| PlaybackError(e.0))?;
            instance_id = Some(instance.id);
            let track = self
                .0
                .catalog
                .track(track_id, false)
                .await
                .map_err(|e| PlaybackError(e.protocol()))?;
            platform = Some(track.platform.clone());
            let ready = self.0.sources.ensure_instance(id).await;
            if let Err(error) = &ready {
                match error.0.code {
                    ErrorCode::Timeout => return Err(PlaybackError::unavailable("timeout")),
                    ErrorCode::Busy => return Err(PlaybackError::busy()),
                    _ => {}
                }
            }
            let fingerprint = self.sync_configuration().await?;
            let values = self.0.settings.snapshot();
            let options = Options {
                fingerprint,
                mode: values.stream_mode,
                selection: values.source_selection,
                concurrency: 1,
                ttl: 0,
                preference: lxsc_proto::host::DeliveryPreference::Proxy,
                secure: false,
                head: false,
                prefetch: false,
                gate: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            };
            let lanes: VecDeque<_> = [SourceRole::Normal, SourceRole::Fallback]
                .into_iter()
                .flat_map(|role| self.lanes(std::slice::from_ref(&track), quality, &options, role))
                .filter(|lane| lane.candidate.id == id)
                .collect();
            if lanes.is_empty() {
                let instance = self.0.sources.view(id).map_err(|e| PlaybackError(e.0))?;
                diagnostic = Some(no_source_diagnostic(&instance, &track, ready.is_ok()));
                return Err(PlaybackError::unavailable("no_source"));
            }
            ready.map_err(|error| PlaybackError(error.0))?;
            let selected = self
                .race(lanes, &options, &options.condition_key(&track), &events)
                .await
                .map_err(|failure| failure.error())?;
            Ok(super::SourceTest {
                track: selected.track.without_extra(),
                media: lxsc_proto::host::PlaybackMedia {
                    delivery: lxsc_proto::host::MediaDelivery::Proxy,
                    quality: selected.quality,
                    content_type: selected.media.content_type,
                    length: selected.media.length,
                    etag: selected.media.etag,
                    last_modified: selected.media.last_modified,
                    digest: selected.media.digest,
                },
            })
        })
        .await
        .unwrap_or_else(|_| Err(PlaybackError::unavailable("timeout")));
        result.map_err(|mut error| {
            let (message, detail) =
                diagnostic.unwrap_or_else(|| test_failure_diagnostic(&error, &events.snapshot()));
            error.0.message = message;
            // 日志原因也使用白名单，不读取插件的任意 message/reason 或未知错误码。
            let reason = match error.0.reason.as_deref() {
                Some(reason @ ("no_source" | "exhausted" | "timeout" | "decoder_unavailable")) => {
                    reason
                }
                _ if error.0.code == ErrorCode::Busy => "busy",
                _ => "other",
            };
            // 准入或总预算可能在读取元数据前失败，仍补齐已确认的实例和合法平台。
            // 不存在的实例及非法曲目标识只记 unknown，不回显任意请求文本。
            let instance_id =
                instance_id.or_else(|| self.0.sources.view(id).ok().map(|instance| instance.id));
            let platform = platform.or_else(|| {
                crate::catalog::ids::parse_track_id(track_id)
                    .ok()
                    .map(|track| track.platform.to_owned())
            });
            tracing::warn!(
                instance_id = instance_id.as_deref().unwrap_or("unknown"),
                platform = platform.as_deref().unwrap_or("unknown"),
                quality = %quality,
                reason,
                detail,
                "音源测试取链失败"
            );
            error
        })
    }

    pub(super) async fn resolve(
        &self,
        track: Track,
        quality: Quality,
        options: Options,
        events: TraceEvents,
    ) -> Result<Selected, PlaybackError> {
        let key = options.condition_key(&track);
        let now = now_ms();
        if self
            .0
            .caches
            .lock()
            .unwrap()
            .final_failed(&key, quality.rank(), now)
            && !options.prefetch
        {
            events.event(
                "failure_cache",
                None,
                Some(&track.platform),
                Some(quality),
                true,
                Some("exhausted"),
                Duration::ZERO,
            );
            return Err(PlaybackError::unavailable("exhausted"));
        }
        let conclusion = self
            .0
            .caches
            .lock()
            .unwrap()
            .conclusion(&key, quality.rank(), now);
        if let Some(conclusion) = conclusion {
            events.event(
                "substitute_cache",
                None,
                Some(&conclusion.track.platform),
                Some(quality),
                true,
                None,
                Duration::ZERO,
            );
            if let Some(selected) = self
                .cached_url(&conclusion.track, quality, &options, &key, &events)
                .await?
            {
                return Ok(selected);
            }
            let result = if conclusion.fallback {
                self.fallback(
                    std::slice::from_ref(&conclusion.track),
                    quality,
                    &options,
                    &key,
                    &events,
                )
                .await
            } else {
                self.race(
                    self.lanes(
                        std::slice::from_ref(&conclusion.track),
                        quality,
                        &options,
                        SourceRole::Normal,
                    ),
                    &options,
                    &key,
                    &events,
                )
                .await
            };
            if let Ok(selected) = result {
                return Ok(selected);
            }
            self.0.caches.lock().unwrap().substitutes.remove(&key);
        }
        if let Some(selected) = self
            .cached_url(&track, quality, &options, &key, &events)
            .await?
        {
            return Ok(selected);
        }
        let home_failed = self
            .0
            .caches
            .lock()
            .unwrap()
            .exhausted(&key, quality.rank(), now);
        let hedge = self
            .0
            .caches
            .lock()
            .unwrap()
            .home_failing(&options.platform_key(&track.platform), now)
            && !home_failed;
        let mut tracks = vec![track.clone()];
        let mut failure = Failure::default();
        if hedge {
            events.event(
                "cross_hedge",
                None,
                Some(&track.platform),
                Some(quality),
                false,
                None,
                Duration::ZERO,
            );
            let home = self.race(
                self.lanes(
                    std::slice::from_ref(&track),
                    quality,
                    &options,
                    SourceRole::Normal,
                ),
                &options,
                &key,
                &events,
            );
            let cross = self.cross_race(&track, quality, &options, &key, &events);
            tokio::pin!(home, cross);
            tokio::select! {
                result=&mut home=>match result {
                    Ok(selected)=>{self.home_succeeded(&track,&options);return Ok(selected);},
                    Err(home_failure)=>{self.home_failed(&track,quality,&options,&key,&home_failure);failure.merge(home_failure);let (candidates,result)=cross.await?;tracks.extend(candidates);match result{Ok(selected)=>{self.remember(&key,quality,&selected,false,&options);return Ok(selected);},Err(cross_failure)=>failure.merge(cross_failure)}},
                },
                result=&mut cross=>{let (candidates,result)=result?;tracks.extend(candidates);match result {
                    Ok(selected)=>{self.remember(&key,quality,&selected,false,&options);return Ok(selected);},
                    Err(cross_failure)=>{failure.merge(cross_failure);match home.await{Ok(selected)=>{self.home_succeeded(&track,&options);return Ok(selected);},Err(home_failure)=>{self.home_failed(&track,quality,&options,&key,&home_failure);failure.merge(home_failure);}}},
                }},
            }
        } else {
            if !home_failed {
                match self
                    .race(
                        self.lanes(
                            std::slice::from_ref(&track),
                            quality,
                            &options,
                            SourceRole::Normal,
                        ),
                        &options,
                        &key,
                        &events,
                    )
                    .await
                {
                    Ok(selected) => {
                        self.home_succeeded(&track, &options);
                        return Ok(selected);
                    }
                    Err(home_failure) => {
                        self.home_failed(&track, quality, &options, &key, &home_failure);
                        failure.merge(home_failure);
                    }
                }
            } else {
                failure.had_candidate = true;
                events.event(
                    "home_failure_cache",
                    None,
                    Some(&track.platform),
                    Some(quality),
                    true,
                    None,
                    Duration::ZERO,
                );
            }
            let (candidates, result) = self
                .cross_race(&track, quality, &options, &key, &events)
                .await?;
            tracks.extend(candidates);
            match result {
                Ok(selected) => {
                    self.remember(&key, quality, &selected, false, &options);
                    return Ok(selected);
                }
                Err(cross_failure) => failure.merge(cross_failure),
            }
        }
        // 预算/取消/本机忙不能伪装成 normal 已经全部确认失败，不能抢跑兜底。
        if failure.inconclusive {
            return Err(failure.error());
        }
        match self
            .fallback(&tracks, quality, &options, &key, &events)
            .await
        {
            Ok(selected) => {
                self.remember(&key, quality, &selected, true, &options);
                Ok(selected)
            }
            Err(fallback_failure) => {
                failure.merge(fallback_failure);
                if !options.prefetch
                    && !failure.inconclusive
                    && failure.had_candidate
                    && self.fingerprint() == options.fingerprint
                {
                    self.0
                        .caches
                        .lock()
                        .unwrap()
                        .mark_failed(key, quality.rank(), true, now_ms());
                }
                Err(failure.error())
            }
        }
    }

    fn remember(
        &self,
        key: &str,
        quality: Quality,
        selected: &Selected,
        fallback: bool,
        options: &Options,
    ) {
        if self.fingerprint() == options.fingerprint {
            self.0.caches.lock().unwrap().remember(
                key.into(),
                quality.rank(),
                selected.track.clone(),
                fallback,
                now_ms(),
            );
        }
    }
    fn home_succeeded(&self, track: &Track, options: &Options) {
        if self.fingerprint() == options.fingerprint {
            let mut caches = self.0.caches.lock().unwrap();
            caches.home_result(options.platform_key(&track.platform), true, now_ms());
            caches.exhausted.remove(&options.condition_key(track));
        }
    }
    fn home_failed(
        &self,
        track: &Track,
        quality: Quality,
        options: &Options,
        key: &str,
        failure: &Failure,
    ) {
        if !options.prefetch
            && !failure.inconclusive
            && failure.had_candidate
            && self.fingerprint() == options.fingerprint
        {
            let mut caches = self.0.caches.lock().unwrap();
            caches.mark_failed(key.into(), quality.rank(), false, now_ms());
            caches.home_result(options.platform_key(&track.platform), false, now_ms());
        }
    }
    async fn cross_race(
        &self,
        track: &Track,
        quality: Quality,
        options: &Options,
        key: &str,
        events: &TraceEvents,
    ) -> Result<(Vec<Track>, Raced), PlaybackError> {
        let started = Instant::now();
        let candidates =
            tokio::time::timeout(CROSS_LIMIT, self.0.catalog.cross_candidates(track)).await;
        let error = match &candidates {
            Err(_) => Some("timeout"),
            Ok(Err(_)) => Some("upstream"),
            _ => None,
        };
        events.event(
            "cross_search",
            None,
            Some(&track.platform),
            Some(quality),
            false,
            error,
            started.elapsed(),
        );
        let candidates = match candidates {
            Ok(Ok(values)) => values,
            Err(_) => {
                return Ok((
                    vec![],
                    Err(Failure {
                        inconclusive: true,
                        timed_out: true,
                        ..Default::default()
                    }),
                ));
            }
            Ok(Err(_)) => {
                return Ok((
                    vec![],
                    Err(Failure {
                        inconclusive: true,
                        ..Default::default()
                    }),
                ));
            }
        };
        let lanes = self.lanes(&candidates, quality, options, SourceRole::Normal);
        let result = self.race(lanes, options, key, events).await;
        Ok((candidates, result))
    }

    fn lanes(
        &self,
        tracks: &[Track],
        quality: Quality,
        options: &Options,
        role: SourceRole,
    ) -> VecDeque<Lane> {
        let mut lanes = Vec::new();
        for track in tracks {
            for candidate in
                self.0
                    .sources
                    .candidates(&track.platform, SourceAction::MusicUrl, role)
            {
                let qualities = quality_chain(
                    quality,
                    &candidate.qualities(&track.platform),
                    &track.qualities,
                );
                if !qualities.is_empty() {
                    lanes.push(Lane {
                        candidate,
                        track: track.clone(),
                        qualities: qualities.into(),
                        original: quality,
                    });
                }
            }
        }
        // 健康等级先于虚标高音质；同健康组再比较音质、评分与创建顺序。
        let quality = options.selection == SourceSelection::Quality;
        lanes.sort_by(|a, b| {
            a.candidate
                .tier
                .cmp(&b.candidate.tier)
                .then_with(|| a.candidate.health.cmp(&b.candidate.health))
                .then_with(|| {
                    if quality {
                        b.qualities
                            .front()
                            .map_or(0, |q| q.rank())
                            .cmp(&a.qualities.front().map_or(0, |q| q.rank()))
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
                .then_with(|| b.candidate.score.total_cmp(&a.candidate.score))
                .then_with(|| a.candidate.created_at.cmp(&b.candidate.created_at))
                .then_with(|| a.candidate.id.cmp(&b.candidate.id))
        });
        lanes.into()
    }

    async fn race(
        &self,
        mut pending: VecDeque<Lane>,
        options: &Options,
        key: &str,
        events: &TraceEvents,
    ) -> Raced {
        let mut failure = Failure::default();
        let mut active: FuturesUnordered<BoxFuture<'_, (Lane, Quality, Attempt)>> =
            FuturesUnordered::new();
        let mut ranks = BTreeMap::new();
        let mut best: Option<Selected> = None;
        let mut grace = None;
        let mut refresh = VecDeque::new();
        let mut refreshed = false;
        // 当前层级：同层车道并列竞速，本层在途车道全部结束且无成功后才启动更高层。
        let mut tier = None;
        let concurrency = options.concurrency.max(1);
        let initial_batch = concurrency.min(2);
        let mut launch_budget = initial_batch;
        let mut hedge_deadline = None;
        let mut hedge_delay = Duration::from_millis(400);
        let mut explore = false;
        loop {
            if active.is_empty() && best.is_none() && !pending.is_empty() {
                launch_budget = initial_batch;
                hedge_deadline = None;
                explore = false;
                let next_tier = pending.front().unwrap().candidate.tier;
                let delays: Vec<_> = pending
                    .iter()
                    .take_while(|lane| lane.candidate.tier == next_tier)
                    .filter(|lane| lane.candidate.health == HealthTier::Healthy)
                    .map(|lane| lane.candidate.hedge_delay.as_millis() as u64)
                    .collect();
                hedge_delay = Duration::from_millis(if delays.is_empty() {
                    400
                } else {
                    (delays.iter().sum::<u64>() / delays.len() as u64).clamp(300, 800)
                });
            }
            while best.is_none() && active.len() < concurrency && launch_budget > 0 {
                let Some(next) = pending.front().map(|lane| lane.candidate.tier) else {
                    break;
                };
                if !active.is_empty() && tier != Some(next) {
                    break;
                }
                if !explore
                    && pending.front().unwrap().candidate.health != HealthTier::Healthy
                    && ranks
                        .values()
                        .any(|(_, health)| *health == HealthTier::Healthy)
                {
                    // 首波不让降级/半开源抢占健康源；失败耗尽或对冲到期才探索。
                    break;
                }
                let mut lane = pending.pop_front().expect("队首车道刚刚确认存在");
                if tier.is_some_and(|current| next > current) {
                    events.event(
                        "tier_advance",
                        Some(&lane.candidate),
                        Some(&lane.track.platform),
                        lane.qualities.front().copied(),
                        false,
                        None,
                        Duration::ZERO,
                    );
                }
                tier = Some(next);
                failure.had_candidate = true;
                if let Some(pause) = self.0.sources.pause(&lane.candidate, &lane.track.platform) {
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
                    continue;
                }
                let quality = lane.qualities.pop_front().expect("候选音质链非空");
                let id = format!("{}:{}", lane.candidate.id, lane.track.host_id());
                ranks.insert(id, (quality.rank(), lane.candidate.health));
                launch_budget -= 1;
                active.push(Box::pin(async move {
                    let result = self.attempt(&lane, quality, options, key, events).await;
                    (lane, quality, result)
                }));
            }
            if let Some(selected) = &best
                && (options.selection == SourceSelection::Speed
                    || ranks
                        .values()
                        .all(|(rank, _)| *rank <= selected.quality.rank()))
            {
                return Ok(best.take().unwrap());
            }
            if active.is_empty() {
                if let Some(selected) = best {
                    return Ok(selected);
                }
                if !pending.is_empty() {
                    continue;
                }
                if !refreshed && !refresh.is_empty() {
                    pending = std::mem::take(&mut refresh);
                    // 重装后的补试同样逐层进行。
                    pending
                        .make_contiguous()
                        .sort_by_key(|lane| lane.candidate.tier);
                    tier = None;
                    refreshed = true;
                    continue;
                }
                return Err(failure);
            }
            let can_hedge = best.is_none()
                && active.len() < concurrency
                && pending
                    .front()
                    .is_some_and(|lane| Some(lane.candidate.tier) == tier);
            if can_hedge {
                hedge_deadline.get_or_insert_with(|| Instant::now() + hedge_delay);
            } else {
                hedge_deadline = None;
            }
            let value = if let Some(deadline) = grace {
                tokio::select! {biased; value=active.next()=>value,()=sleep_until(deadline)=>return Ok(best.expect("音质等待窗口只有成功后才存在"))}
            } else if let Some(deadline) = hedge_deadline {
                tokio::select! {
                    biased;
                    value=active.next()=>value,
                    ()=sleep_until(deadline)=>{
                        launch_budget = initial_batch;
                        explore = true;
                        hedge_deadline = None;
                        continue;
                    }
                }
            } else {
                active.next().await
            };
            let Some((lane, quality, result)) = value else {
                continue;
            };
            ranks.remove(&format!("{}:{}", lane.candidate.id, lane.track.host_id()));
            match result {
                Ok(selected) => {
                    let better = best
                        .as_ref()
                        .is_none_or(|old| selected.quality.rank() > old.quality.rank());
                    if better {
                        best = Some(selected);
                    }
                    grace.get_or_insert_with(|| Instant::now() + QUALITY_GRACE);
                }
                Err(miss) => {
                    if let Some(error) = miss.fatal {
                        // 本机缺解码器不是源失败，立即终止；保留已经验证过的结果则可交付。
                        if let Some(selected) = best {
                            return Ok(selected);
                        }
                        return Err(Failure {
                            inconclusive: true,
                            busy: error.0.code == ErrorCode::Busy,
                            decoder_unavailable: error.0.reason.as_deref()
                                == Some("decoder_unavailable"),
                            ..failure
                        });
                    }
                    failure.merge(miss.failure);
                    launch_budget = launch_budget.saturating_add(1).min(initial_batch);
                    hedge_deadline = None;
                    if best.is_none() {
                        if miss.refresh && !refreshed {
                            let mut retry = lane.clone();
                            retry.qualities = vec![quality].into();
                            refresh.push_back(retry);
                        }
                        if !miss.stop && !lane.qualities.is_empty() {
                            let index = pending
                                .iter()
                                .rposition(|next| next.candidate.tier == lane.candidate.tier)
                                .map_or(0, |index| index + 1);
                            pending.insert(index, lane);
                        }
                    }
                }
            }
        }
    }

    async fn fallback(
        &self,
        tracks: &[Track],
        quality: Quality,
        options: &Options,
        key: &str,
        events: &TraceEvents,
    ) -> Raced {
        let mut failure = Failure::default();
        // 实例按层级、再按创建顺序，单实例的整条音质链完成后才轮到下一实例；不参与竞速。
        let mut lanes = self
            .lanes(tracks, quality, options, SourceRole::Fallback)
            .into_iter()
            .collect::<Vec<_>>();
        lanes.sort_by(|a, b| {
            a.candidate
                .tier
                .cmp(&b.candidate.tier)
                .then_with(|| a.candidate.created_at.cmp(&b.candidate.created_at))
                .then_with(|| a.candidate.id.cmp(&b.candidate.id))
        });
        for mut lane in lanes {
            failure.had_candidate = true;
            while let Some(quality) = lane.qualities.pop_front() {
                events.event(
                    "fallback",
                    Some(&lane.candidate),
                    Some(&lane.track.platform),
                    Some(quality),
                    false,
                    None,
                    Duration::ZERO,
                );
                match self.attempt(&lane, quality, options, key, events).await {
                    Ok(selected) => return Ok(selected),
                    Err(miss) => {
                        failure.merge(miss.failure);
                        if miss.fatal.is_some() {
                            return Err(failure);
                        }
                        if miss.stop {
                            break;
                        }
                    }
                }
            }
        }
        Err(failure)
    }
}

fn no_source_diagnostic(
    instance: &SourceView,
    track: &Track,
    ready: bool,
) -> (String, &'static str) {
    if !instance.enabled {
        ("该音源实例当前已停用，请先启用后再测试".into(), "disabled")
    } else if instance.state != "ready" || !ready {
        (
            "该音源实例尚未就绪，请检查配置与插件状态".into(),
            "not_ready",
        )
    } else if !instance.capabilities.iter().any(|capability| {
        capability.platform == track.platform
            && capability.actions.contains(&SourceAction::MusicUrl)
    }) {
        (
            format!("该音源实例不支持当前曲目平台（{}）", track.platform),
            "unsupported_platform",
        )
    } else {
        ("该音源实例未声明支持所选音质".into(), "unsupported_quality")
    }
}

// 只采用尾部关键事件的机器类别，不能把事件中的任意字符串插入错误或日志。
pub(super) fn test_failure_diagnostic(
    error: &PlaybackError,
    events: &[PlaybackEvent],
) -> (String, &'static str) {
    if error.0.reason.as_deref() == Some("decoder_unavailable") {
        return (
            "宿主音频解码器不可用，请检查 FFmpeg 部署".into(),
            "decoder_unavailable",
        );
    }
    if error.0.code == ErrorCode::Busy {
        return ("播放请求过多，请稍后重试".into(), "busy");
    }
    for event in events.iter().rev() {
        let Some(category) = event.error.as_deref() else {
            continue;
        };
        match event.stage.as_str() {
            "music_url" => {
                let (message, detail) = match category {
                    "auth" => ("音源鉴权失败，请检查 API 密钥或凭据是否有效", "auth"),
                    "rate_limited" => ("音源触发限流或额度用尽，请稍后重试", "rate_limited"),
                    "no_quality" | "not_found" => {
                        ("音源未返回该曲目在所选音质下的可用播放地址", "no_quality")
                    }
                    "invalid_response" => (
                        "音源返回了无法识别的响应或地址被安全策略拒绝",
                        "invalid_response",
                    ),
                    "timeout" | "budget_timeout" => {
                        ("音源取链超时，请检查网络或上游接口响应速度", "timeout")
                    }
                    "upstream" => ("音源上游接口暂不可用或网络请求失败", "upstream"),
                    "private_address" => (
                        "音源上游域名解析到了私网或保留地址，已被出站安全策略拦截（常见于代理软件的 fake-ip 模式）；请在设置中允许私网地址，或让该域名解析到真实公网地址",
                        "private_address",
                    ),
                    "service_unavailable" => (
                        "音源上游服务暂停或正在熔断恢复，请稍后重试",
                        "service_unavailable",
                    ),
                    "quota_exhausted" => (
                        "音源调用额度已用尽，请等待额度重置或补充额度",
                        "quota_exhausted",
                    ),
                    _ => (
                        "音源未能提供可播放地址，请检查实例与上游状态",
                        "music_url_failed",
                    ),
                };
                return (message.into(), detail);
            }
            "media_probe" => {
                let (classification, detail) = match category {
                    "timeout" => ("请求超时", "media_probe_timeout"),
                    "non_audio" => ("返回内容不是音频", "media_probe_non_audio"),
                    "invalid_audio" => ("音频解码失败", "media_probe_invalid_audio"),
                    "incomplete_audio" => ("音频内容不完整", "media_probe_incomplete_audio"),
                    "upstream_status" => ("上游 HTTP 状态失败", "media_probe_upstream_status"),
                    "expired" => ("播放地址已失效", "media_probe_expired"),
                    "rate_limited" => ("上游限流或额度用尽", "media_probe_rate_limited"),
                    "private_address" => ("私网地址被安全策略拦截", "media_probe_private_address"),
                    "upstream" => ("网络请求失败", "media_probe_upstream"),
                    _ => ("无法完成音频验证", "media_probe_failed"),
                };
                return (
                    format!("音源已返回地址，但音频可播放性验证失败（{classification}）"),
                    detail,
                );
            }
            "attempt" if category == "budget_timeout" => {
                return (
                    "音源取链超时，请检查网络或上游接口响应速度".into(),
                    "budget_timeout",
                );
            }
            "quality_check" => {
                return (
                    "音源返回了无法识别的响应或地址被安全策略拒绝".into(),
                    "quality_above_request",
                );
            }
            "source_paused" => {
                return (
                    "该音源实例当前处于限流或故障暂停，请稍后重试".into(),
                    "paused",
                );
            }
            _ => {}
        }
    }
    if error.0.reason.as_deref() == Some("timeout") {
        (
            "音源取链超时，请检查网络或上游接口响应速度".into(),
            "timeout",
        )
    } else {
        (
            "音源未能提供可播放地址，请检查实例与上游状态".into(),
            "unavailable",
        )
    }
}

/// None 关闭缓存，Some(None) 永久；所有临时降档/签名链仍使用收紧后的上限。
pub(super) fn cache_ttl(
    seconds: i64,
    requested: Quality,
    resolved: Quality,
    platform: &str,
    role: SourceRole,
) -> Option<Option<i64>> {
    if seconds == 0 {
        return None;
    }
    let mut ttl = (seconds > 0).then(|| seconds.saturating_mul(1000));
    let mut cap = None;
    if resolved.rank() < requested.rank() {
        cap = Some(300_000);
    }
    if platform == "tx" {
        cap = Some(cap.map_or(60_000, |old: i64| old.min(60_000)));
    }
    if role == SourceRole::Fallback {
        cap = Some(cap.map_or(600_000, |old| old.min(600_000)));
    }
    if let Some(cap) = cap {
        ttl = Some(ttl.map_or(cap, |old| old.min(cap)));
    }
    Some(ttl)
}
