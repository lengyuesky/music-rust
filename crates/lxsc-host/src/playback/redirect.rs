//! 302 之后只有客户端能观察直连结果。短期内重复从头取流时，给该客户端一次换链机会。

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Weak},
    time::Duration,
};

use futures_util::{
    FutureExt, StreamExt,
    future::{BoxFuture, Shared},
    stream,
};
use http::{Method, header};
use lxsc_proto::{
    Quality, SourceRole, Track,
    host::{MediaDelivery, PlaybackPrepareRequest, PlaybackPurpose},
};
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use super::{Options, Playback, PlaybackError, Selected, selection::cache_ttl, work::TraceEvents};
use crate::{
    db::{PlaybackUrl, now_ms},
    router::ClientRequest,
    settings::StreamMode,
    sources::HealthTier,
};

const MIN_RETRY: Duration = Duration::from_millis(250);
const RETRY_WINDOW: Duration = Duration::from_secs(20);
const RETRY_BUDGET: Duration = Duration::from_millis(1200);
const MAX_SESSIONS: usize = 512;
const MAX_AGE: Duration = Duration::from_secs(600);

type DigestKey = [u8; 32];
type RetryResult = Result<Option<Selected>, &'static str>;

struct Retry {
    result: Shared<BoxFuture<'static, RetryResult>>,
    trace: TraceEvents,
}

// 共享任务独立保留取链与验音事件。每个等待者在完成或取消时只复制一次当前进度。
struct RetryTrace<'a> {
    shared: &'a TraceEvents,
    request: &'a TraceEvents,
}

impl Drop for RetryTrace<'_> {
    fn drop(&mut self) {
        self.request.extend(self.shared.snapshot());
    }
}

struct Start {
    at: Instant,
    track_id: String,
    instance: String,
    url: DigestKey,
    retry_ended: bool,
}

#[derive(Default)]
pub(super) struct Redirects {
    sessions: HashMap<DigestKey, Session>,
    current: HashMap<DigestKey, Current>,
}

struct SessionKey {
    client: DigestKey,
    key: DigestKey,
    original: String,
}

struct Session {
    identity: Arc<SessionKey>,
    last_used: Instant,
    history: History,
}

struct Current {
    identity: Arc<SessionKey>,
    // 同曲即使更换音质也延续本轮。切走再返回后，各档旧计时都应结束。
    since: Instant,
    started: Instant,
}

impl Redirects {
    fn history(&mut self, identity: &Arc<SessionKey>) -> Option<&mut History> {
        let session = self.sessions.get_mut(&identity.key)?;
        // 清缓存或逐出后，相同请求条件重建的记录不能接收旧票据。
        if !Arc::ptr_eq(&session.identity, identity) {
            return None;
        }
        // 仅在读取该曲时结算切歌，避免每次起播遍历所有历史。
        if let Some(current) = self.current.get(&identity.client)
            && let Some(last) = &mut session.history.last
            && (current.identity.original != identity.original || last.at < current.since)
        {
            last.retry_ended = true;
        }
        Some(&mut session.history)
    }
}

#[derive(Default)]
struct History {
    last: Option<Start>,
    start_generation: u64,
    // 只在这个客户端内暂避，不能据此扣分或删除共享直链。
    avoided: Vec<(String, DigestKey)>,
    alternate: Option<PlaybackUrl>,
    retry_after: Option<Instant>,
    offset: usize,
    pending: Weak<Retry>,
}

// 随票据传到交付阶段，放弃、过期或归属检查失败均不会切换后续分段的地址。
pub(super) struct Redirect {
    identity: Arc<SessionKey>,
    from_start: bool,
    expected_generation: u64,
    requested: Quality,
    ttl: i64,
    retry: Option<Arc<Retry>>,
}

impl Redirect {
    pub(super) fn delivered(self, playback: &Playback, selected: &Selected, started: Instant) {
        let url = Sha256::digest(&selected.url).into();
        let mut caches = playback.0.caches.lock().unwrap();
        let redirects = &mut caches.redirects;
        if !self.from_start {
            if let Some(history) = redirects.history(&self.identity)
                && history.start_generation == self.expected_generation
                && let Some(last) = &mut history.last
                && last.url == url
            {
                last.retry_ended = true;
            }
            return;
        }
        // 切歌后才送达的旧票据仍可供续读，但不能开始新一轮重试。
        let previous = redirects.current.get(&self.identity.client);
        let late = previous.is_some_and(|current| started < current.started);
        let since = previous
            .filter(|current| current.identity.original == self.identity.original)
            .map(|current| current.since);
        let Some(history) = redirects.history(&self.identity) else {
            return;
        };
        if history.last.as_ref().is_some_and(|last| started < last.at) {
            return;
        }
        let now = Instant::now();
        if let Some(retry) = self.retry {
            if !history.pending.ptr_eq(&Arc::downgrade(&retry)) {
                return;
            }
            if matches!(retry.result.peek(), Some(Ok(Some(_)))) {
                let ttl = cache_ttl(
                    self.ttl,
                    self.requested,
                    selected.quality,
                    &selected.track.platform,
                    selected.candidate.role,
                )
                .flatten()
                .unwrap_or(i64::MAX);
                history.alternate = Some(PlaybackUrl {
                    expires_at: selected
                        .created_at
                        .saturating_add(ttl.min(MAX_AGE.as_millis() as i64)),
                    ..selected.cache_entry()
                });
                if let Some(last) = history.last.take() {
                    if history.avoided.len() == 3 {
                        history.avoided.remove(0);
                    }
                    history.avoided.push((last.instance, last.url));
                }
                history.offset = 0;
            } else {
                history.retry_after = Some(now + Duration::from_secs(5));
                history.offset = history.offset.wrapping_add(1);
            }
        } else if let Some(last) = history.last.as_ref()
            && since.is_some_and(|since| last.at >= since)
            && last.url == url
            && (history.pending.strong_count() > 0
                || (!last.retry_ended && now.duration_since(last.at) <= RETRY_WINDOW))
        {
            // 成组请求按首次跳转计时，避免密集重试持续推迟换链。
            return;
        } else {
            history.avoided.clear();
            history.retry_after = None;
            history.offset = 0;
        }
        history.pending = Weak::new();
        history.start_generation = history.start_generation.wrapping_add(1);
        history.last = Some(Start {
            at: now,
            track_id: selected.track.host_id(),
            instance: selected.candidate.id.clone(),
            url,
            retry_ended: late,
        });
        if !late {
            redirects.current.insert(
                self.identity.client,
                Current {
                    identity: self.identity,
                    since: since.unwrap_or(now),
                    started,
                },
            );
        }
    }
}

impl Playback {
    pub(super) fn redirect_session(
        &self,
        request: &PlaybackPrepareRequest,
        context: &ClientRequest,
        track: &Track,
        quality: Quality,
        options: &Options,
        from_start: bool,
    ) -> Option<Redirect> {
        if options.ttl == 0
            || !options.can_redirect_get()
            || request.purpose != PlaybackPurpose::Stream
        {
            return None;
        }
        // 客户端可能不提供 session。仅在内存中保留请求身份摘要，供同一设备后续分段使用。
        let mut hash = Sha256::new();
        hash.update(request.user_id.to_be_bytes());
        for part in [
            context.plugin_id.as_bytes(),
            request.client.name.as_bytes(),
            request
                .client
                .session
                .as_deref()
                .unwrap_or_default()
                .as_bytes(),
            context.client_ip.to_string().as_bytes(),
            context
                .headers
                .get(header::USER_AGENT)
                .map_or(&[][..], |s| s.as_bytes()),
        ] {
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part);
        }
        let client = hash.clone().finalize().into();
        // HEAD 预检需读取后续 GET 的同一份资源，交付策略仍按实际方法决定。
        for part in [
            options.condition_key_for(track, false).as_bytes(),
            quality.as_str().as_bytes(),
        ] {
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part);
        }
        let key = hash.finalize().into();
        let now = Instant::now();
        let mut caches = self.0.caches.lock().unwrap();
        let Redirects { sessions, current } = &mut caches.redirects;
        let previous_count = sessions.len();
        sessions.retain(|_, session| now.duration_since(session.last_used) < MAX_AGE);
        if context.method != Method::HEAD
            && sessions.len() >= MAX_SESSIONS
            && !sessions.contains_key(&key)
            && let Some(oldest) = sessions
                .iter()
                .min_by_key(|(_, session)| session.last_used)
                .map(|(key, _)| *key)
        {
            sessions.remove(&oldest);
        }
        // 即使刚起播的曲目先被逐出，其余曲目仍需知道这台设备已切歌。
        if sessions.len() != previous_count {
            let clients: HashSet<_> = sessions.values().map(|s| s.identity.client).collect();
            current.retain(|client, _| clients.contains(client));
        }
        if context.method == Method::HEAD && !sessions.contains_key(&key) {
            return None;
        }
        let session = sessions.entry(key).or_insert_with(|| Session {
            identity: Arc::new(SessionKey {
                client,
                key,
                original: request.track_id.clone(),
            }),
            last_used: now,
            history: History::default(),
        });
        session.last_used = now;
        Some(Redirect {
            identity: session.identity.clone(),
            from_start,
            // 首次起播和分段可并发准备。起播前准备的分段只能结束第一轮的重试计时。
            expected_generation: session.history.start_generation.max(1),
            requested: quality,
            ttl: options.ttl,
            retry: None,
        })
    }

    pub(super) async fn resume_redirect(
        &self,
        session: &Redirect,
        track: &Track,
        options: &Options,
        events: &TraceEvents,
    ) -> Result<Option<Selected>, PlaybackError> {
        let started = Instant::now();
        // 强制跳转时跨平台首播的共享提示仅保留 5 秒。预检和分段可继续
        // 查找本次已交付的曲目，但必须使用仍在有效期内的同一地址。
        let (alternate, previous) = {
            let mut caches = self.0.caches.lock().unwrap();
            let Some(history) = caches.redirects.history(&session.identity) else {
                return Ok(None);
            };
            let previous = history
                .last
                .as_ref()
                .filter(|last| {
                    options.mode == StreamMode::ForceRedirect
                        && !session.from_start
                        && last.at.elapsed() < MAX_AGE
                        && last.track_id != track.host_id()
                })
                .map(|last| (last.track_id.clone(), last.url));
            (history.alternate.clone(), previous)
        };
        let (cached, stage) = if let Some(alternate) = alternate {
            (alternate, "redirect_resume")
        } else if let Some((track_id, digest)) = previous {
            let Some(entry) = self
                .0
                .db
                .playback_url(
                    options.fingerprint.clone(),
                    track_id,
                    session.requested,
                    now_ms(),
                )
                .await
                .map_err(PlaybackError::database)?
            else {
                return Ok(None);
            };
            if DigestKey::from(Sha256::digest(&entry.url)) != digest {
                return Ok(None);
            }
            (entry, "substitute_cache")
        } else {
            return Ok(None);
        };
        let resolved;
        let actual = if cached.track_id == track.host_id() {
            track
        } else if let Ok(other) = self.0.catalog.track(&cached.track_id, true).await {
            resolved = other;
            &resolved
        } else {
            return Ok(None);
        };
        if (cached.expires_at == 0 || cached.expires_at > now_ms())
            && let Some(selected) = self
                .verify_cached_url(
                    cached.clone(),
                    actual,
                    options,
                    &options.condition_key(track),
                    events,
                )
                .await?
        {
            events.event(
                stage,
                Some(&selected.candidate),
                Some(&actual.platform),
                Some(selected.quality),
                true,
                None,
                started.elapsed(),
            );
            return Ok(Some(selected));
        }
        let mut caches = self.0.caches.lock().unwrap();
        if let Some(history) = caches.redirects.history(&session.identity)
            && history
                .alternate
                .as_ref()
                .is_some_and(|url| url.created_at == cached.created_at)
        {
            history.alternate = None;
        }
        Ok(None)
    }

    pub(super) async fn retry_redirect(
        &self,
        session: &mut Redirect,
        selected: Selected,
        options: &Options,
        events: &TraceEvents,
        started: Instant,
    ) -> Selected {
        // 同一批重试共用取链任务和截止时间。最后一个等待者离开时才取消。
        let retry = {
            let mut caches = self.0.caches.lock().unwrap();
            let Some(history) = caches.redirects.history(&session.identity) else {
                return selected;
            };
            let Some(last) = history.last.as_ref() else {
                return selected;
            };
            let gap = started.saturating_duration_since(last.at);
            if last.retry_ended
                || !(MIN_RETRY..=RETRY_WINDOW).contains(&gap)
                || history.retry_after.is_some_and(|at| started < at)
                || last.url != DigestKey::from(Sha256::digest(&selected.url))
            {
                return selected;
            }
            if let Some(retry) = history.pending.upgrade() {
                retry
            } else {
                let retry = self.shared_alternative(&selected, options, history);
                history.pending = Arc::downgrade(&retry);
                retry
            }
        };
        let begin = Instant::now();
        events.extend(vec![crate::db::PlaybackEvent {
            at: now_ms(),
            stage: "redirect_retry".into(),
            instance_id: Some(selected.candidate.id.clone()),
            ..Default::default()
        }]);
        let choice = {
            let _trace = RetryTrace {
                shared: &retry.trace,
                request: events,
            };
            retry.result.clone().await
        };
        session.retry = Some(retry);
        let Ok(Some(other)) = choice else {
            events.event(
                "redirect_reuse",
                Some(&selected.candidate),
                Some(&selected.track.platform),
                Some(selected.quality),
                selected.cached,
                choice.err(),
                begin.elapsed(),
            );
            return selected;
        };
        events.event(
            "redirect_alternative",
            Some(&other.candidate),
            Some(&other.track.platform),
            Some(other.quality),
            false,
            None,
            begin.elapsed(),
        );
        other
    }

    fn shared_alternative(
        &self,
        selected: &Selected,
        options: &Options,
        history: &History,
    ) -> Arc<Retry> {
        let service = self.clone();
        let selected = selected.clone();
        let options = options.clone();
        let trace = TraceEvents::default();
        let events = trace.clone();
        let avoided = history.avoided.clone();
        let offset = history.offset;
        let attempt = async move {
            tokio::time::timeout(
                RETRY_BUDGET,
                service.alternative(&selected, &options, &events, &avoided, offset),
            )
            .await
            .map_err(|_| "budget_timeout")
        };
        Arc::new(Retry {
            result: attempt.boxed().shared(),
            trace,
        })
    }

    async fn alternative(
        &self,
        selected: &Selected,
        options: &Options,
        events: &TraceEvents,
        avoided: &[(String, DigestKey)],
        offset: usize,
    ) -> Option<Selected> {
        let mut lanes = self.lanes(
            std::slice::from_ref(&selected.track),
            selected.quality,
            options.selection,
            SourceRole::Normal,
        );
        lanes.retain(|lane| {
            lane.candidate.id != selected.candidate.id
                && lane.candidate.health == HealthTier::Healthy
                && lane.qualities.front() == Some(&selected.quality)
                && !avoided.iter().any(|(id, _)| *id == lane.candidate.id)
                && self
                    .0
                    .sources
                    .pause(&lane.candidate, &lane.track.platform)
                    .is_none()
        });
        if lanes.is_empty() {
            return None;
        }
        lanes.rotate_left(offset % lanes.len());
        // 额外取链只用同曲同档主力，复用常规准入、取链及验音。失败后轮换起点。
        let mut attempts = stream::iter(lanes.into_iter().take(3))
            .map(|lane| async move {
                self.attempt(
                    &lane,
                    selected.quality,
                    options,
                    &selected.origin_key,
                    events,
                )
                .await
            })
            .buffer_unordered(options.concurrency.clamp(1, 2));
        while let Some(result) = attempts.next().await {
            if let Ok(other) = result
                && other.quality == selected.quality
                && options.delivery(&other.url) == MediaDelivery::Redirect
                && other.url != selected.url
                && !avoided
                    .iter()
                    .any(|(_, old)| *old == DigestKey::from(Sha256::digest(&other.url)))
            {
                return Some(other);
            }
        }
        None
    }
}
