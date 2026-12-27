//! 单候选取链、媒体探测与直链缓存。

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use lxsc_proto::{ErrorCode, Quality, SourceRole, Track, source::SourceAction};
use tokio::time::Instant;

use super::selection::{Attempt, Failure, Lane, Miss, cache_ttl};
use super::work::TraceEvents;
use super::{ATTEMPT_LIMIT, Options, Playback, PlaybackError, Selected};
use crate::{
    db::{PlaybackUrl, now_ms},
    media::probe::{MediaInfo, ProbeError},
    sources::Candidate,
};

/// 音源脚本常把 CDN 直链从 https 改写成 http；已确认证书有效的域名改回 https。
/// 多级子域名（如 `x.sycdn.kuwo.cn`）不在通配证书内，保持原样。
fn secure_url(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    if parsed.scheme() != "http" || parsed.port().is_some() {
        return None;
    }
    let host = parsed.host_str()?;
    let supported = host == "aqqmusic.tc.qq.com"
        || [".kuwo.cn", ".stream.qqmusic.qq.com"].iter().any(|suffix| {
            host.strip_suffix(suffix)
                .is_some_and(|label| !label.is_empty() && !label.contains('.'))
        });
    // 只换协议，不重新序列化，避免改动签名地址的编码。
    let (scheme, rest) = url.split_at_checked(4)?;
    (supported && scheme.eq_ignore_ascii_case("http")).then(|| format!("https{rest}"))
}

/// 优先验证 https；只有连接失败或超时才退回原地址，签名失效等结论与协议无关。
async fn probe_preferring_https<T, F>(
    url: String,
    probe: impl Fn(String) -> F,
) -> (String, Result<T, ProbeError>)
where
    F: Future<Output = Result<T, ProbeError>>,
{
    if let Some(secure) = secure_url(&url) {
        let result = probe(secure.clone()).await;
        if !matches!(result, Err(ProbeError::Network | ProbeError::Timeout)) {
            return (secure, result);
        }
    }
    let result = probe(url.clone()).await;
    (url, result)
}

struct ProbeFlightGuard {
    caches: Arc<Mutex<super::cache::Caches>>,
    key: String,
    generation: u64,
}
impl Drop for ProbeFlightGuard {
    fn drop(&mut self) {
        let mut caches = self.caches.lock().unwrap();
        if caches
            .inflight
            .get(&self.key)
            .is_some_and(|(generation, _)| *generation == self.generation)
        {
            caches.inflight.remove(&self.key);
        }
    }
}

impl Playback {
    pub(super) async fn attempt(
        &self,
        lane: &Lane,
        quality: Quality,
        options: &Options,
        key: &str,
        events: &TraceEvents,
    ) -> Attempt {
        self.attempt_tracked(lane, quality, options, key, events, &Mutex::default())
            .await
    }

    pub(super) async fn attempt_tracked(
        &self,
        lane: &Lane,
        quality: Quality,
        options: &Options,
        key: &str,
        events: &TraceEvents,
        fetching: &Mutex<Option<Instant>>,
    ) -> Attempt {
        let _permit = options.gate.acquire().await.map_err(|_| Miss {
            failure: Failure {
                inconclusive: true,
                busy: true,
                ..Default::default()
            },
            stop: true,
            refresh: false,
            fatal: Some(PlaybackError::busy()),
        })?;
        match tokio::time::timeout(
            ATTEMPT_LIMIT,
            self.attempt_inner(lane, quality, options, key, events, fetching),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => {
                events.event(
                    "attempt",
                    Some(&lane.candidate),
                    Some(&lane.track.platform),
                    Some(quality),
                    false,
                    Some("budget_timeout"),
                    ATTEMPT_LIMIT,
                );
                Err(Miss {
                    failure: Failure {
                        had_candidate: true,
                        inconclusive: true,
                        timed_out: true,
                        ..Default::default()
                    },
                    stop: true,
                    refresh: false,
                    fatal: None,
                })
            }
        }
    }
    async fn attempt_inner(
        &self,
        lane: &Lane,
        quality: Quality,
        options: &Options,
        key: &str,
        events: &TraceEvents,
        fetching: &Mutex<Option<Instant>>,
    ) -> Attempt {
        let started = Instant::now();
        let call = self
            .0
            .sources
            .begin_call(&lane.candidate, &lane.track.platform, "musicUrl")
            .map_err(|pause| {
                // 与竞速预检查一致；半开占用或检查后进入暂停也保留诊断事件。
                events.event(
                    "source_paused",
                    Some(&lane.candidate),
                    Some(&lane.track.platform),
                    Some(quality),
                    false,
                    Some("paused"),
                    Duration::ZERO,
                );
                Miss {
                    failure: Failure::paused(pause),
                    stop: true,
                    refresh: false,
                    fatal: None,
                }
            })?;
        events.event(
            "music_url_start",
            Some(&lane.candidate),
            Some(&lane.track.platform),
            Some(quality),
            false,
            None,
            Duration::ZERO,
        );
        // 排队、探测及写缓存期间不能当成取链卡顿取消。
        *fetching.lock().unwrap() = Some(started);
        let result = if options.prefetch {
            self.0
                .sources
                .music_url_for_prefetch(&lane.candidate, &lane.track, quality, &call)
                .await
        } else {
            self.0
                .sources
                .music_url_for_attempt(&lane.candidate, &lane.track, quality, lane.original, &call)
                .await
        };
        *fetching.lock().unwrap() = None;
        events.event(
            "music_url",
            Some(&lane.candidate),
            Some(&lane.track.platform),
            Some(quality),
            false,
            // 白名单细分原因比错误码更具体（如私网拦截、上游熔断）；调度仍只按 code 处理。
            result
                .as_ref()
                .err()
                .map(|e| e.0.reason.as_deref().unwrap_or(e.0.code.as_str())),
            started.elapsed(),
        );
        let response = match result {
            Ok(value) => value,
            Err(error) => {
                return Err(Miss {
                    failure: Failure {
                        had_candidate: true,
                        inconclusive: matches!(
                            error.0.code,
                            ErrorCode::Timeout
                                | ErrorCode::RateLimited
                                | ErrorCode::Upstream
                                | ErrorCode::Busy
                                | ErrorCode::Unavailable
                                | ErrorCode::Conflict
                        ),
                        timed_out: error.0.code == ErrorCode::Timeout,
                        busy: error.0.code == ErrorCode::Busy,
                        ..Default::default()
                    },
                    stop: error.stops_lane(),
                    refresh: false,
                    fatal: None,
                });
            }
        };
        let actual = response.quality.unwrap_or(quality);
        // 能力声明限制可请求的档位，不限制上游返回合法的标准降档音质。
        if actual.rank() > quality.rank() {
            events.event(
                "quality_check",
                Some(&lane.candidate),
                Some(&lane.track.platform),
                Some(quality),
                false,
                Some("invalid_response"),
                Duration::ZERO,
            );
            if !options.prefetch && self.fingerprint() == options.fingerprint {
                self.0
                    .sources
                    .report_media(&lane.candidate, &lane.track.platform, false, -1);
            }
            return Err(Miss {
                failure: Failure {
                    had_candidate: true,
                    ..Default::default()
                },
                stop: true,
                refresh: false,
                fatal: None,
            });
        }
        let created_at = self.next_serial();
        let (url, media) = probe_preferring_https(response.url, |url| async move {
            self.probe_url(
                &url,
                &lane.candidate,
                &lane.track,
                actual,
                options,
                events,
                false,
            )
            .await
        })
        .await;
        // 只有新取链的端到端结果记分：网络/超时同样罚源，本机故障和预取不记。
        if !options.prefetch
            && media
                .as_ref()
                .map_or_else(|error| error.source_failure(), |_| true)
            && self.fingerprint() == options.fingerprint
        {
            let ok = media.is_ok();
            let feedback_key = format!(
                "{}:{created_at}:{}:{}",
                options.fingerprint, lane.candidate.id, url
            );
            if self.0.caches.lock().unwrap().feedback(feedback_key, ok) {
                self.0.sources.report_playback(
                    &lane.candidate,
                    &lane.track.platform,
                    ok,
                    actual.rank() < lane.original.rank(),
                    if ok {
                        started.elapsed().as_millis().min(i64::MAX as u128) as i64
                    } else {
                        -1
                    },
                );
            }
        }
        let media = match media {
            Ok(media) => media,
            Err(error) => {
                return Err(Miss {
                    failure: Failure {
                        had_candidate: true,
                        inconclusive: !error.definite(),
                        timed_out: error == ProbeError::Timeout,
                        busy: error == ProbeError::Busy,
                        decoder_unavailable: error == ProbeError::DecoderUnavailable,
                        ..Default::default()
                    },
                    stop: error.stops_lane(),
                    refresh: error.expired(),
                    fatal: matches!(error, ProbeError::DecoderUnavailable | ProbeError::Busy)
                        .then(|| PlaybackError::probe(&error)),
                });
            }
        };
        let selected = Selected {
            track: lane.track.clone(),
            candidate: lane.candidate.clone(),
            url,
            quality: actual,
            media,
            cached: false,
            created_at,
            cache_quality: quality,
            configuration: options.fingerprint.clone(),
            origin_key: key.into(),
        };
        Ok(selected)
    }

    pub(super) async fn cached_url(
        &self,
        track: &Track,
        quality: Quality,
        options: &Options,
        key: &str,
        events: &TraceEvents,
    ) -> Result<Option<Selected>, PlaybackError> {
        if options.ttl == 0 {
            return Ok(None);
        }
        let cached = self
            .0
            .db
            .playback_url(
                options.fingerprint.clone(),
                track.host_id(),
                quality,
                now_ms(),
            )
            .await
            .map_err(PlaybackError::database)?;
        let Some(cached) = cached else {
            return Ok(None);
        };
        self.verify_cached_url(cached, track, options, key, events)
            .await
    }

    pub(super) async fn verify_cached_url(
        &self,
        cached: PlaybackUrl,
        track: &Track,
        options: &Options,
        key: &str,
        events: &TraceEvents,
    ) -> Result<Option<Selected>, PlaybackError> {
        let quality = cached.quality;
        let candidate = [SourceRole::Normal, SourceRole::Fallback]
            .into_iter()
            .flat_map(|role| {
                self.0
                    .sources
                    .candidates(&track.platform, SourceAction::MusicUrl, role)
            })
            .find(|candidate| candidate.id == cached.instance_id);
        let Some(candidate) = candidate else {
            let _ = self
                .0
                .db
                .invalidate_playback_url(options.fingerprint.clone(), cached)
                .await;
            return Ok(None);
        };
        match self
            .probe_url(
                &cached.url,
                &candidate,
                track,
                cached.resolved_quality,
                options,
                events,
                true,
            )
            .await
        {
            Ok(media) => Ok(Some(Selected {
                track: track.clone(),
                candidate,
                url: cached.url,
                quality: cached.resolved_quality,
                media,
                cached: true,
                created_at: cached.created_at,
                cache_quality: cached.quality,
                configuration: options.fingerprint.clone(),
                origin_key: key.into(),
            })),
            Err(error @ (ProbeError::DecoderUnavailable | ProbeError::Busy)) => {
                // 本机故障不代表直链失效，保留缓存供后续请求重试。
                Err(PlaybackError::probe(&error))
            }
            Err(error) => {
                let _ = self
                    .0
                    .db
                    .invalidate_playback_url(options.fingerprint.clone(), cached)
                    .await;
                events.event(
                    "url_cache_invalidated",
                    Some(&candidate),
                    Some(&track.platform),
                    Some(quality),
                    true,
                    Some(error.category()),
                    Duration::ZERO,
                );
                Ok(None)
            }
        }
    }

    // 配置代次保护共享探测，取链身份由端到端反馈单独处理。
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn probe_url(
        &self,
        url: &str,
        candidate: &Candidate,
        track: &Track,
        quality: Quality,
        options: &Options,
        events: &TraceEvents,
        cached: bool,
    ) -> Result<MediaInfo, ProbeError> {
        let direct = options.delivery(url) == lxsc_proto::host::MediaDelivery::Redirect;
        let key = format!(
            "{}:{}:{}:{}:{}:{}:{direct}",
            options.fingerprint,
            candidate.id,
            candidate.fingerprint,
            track.duration_ms,
            quality.as_str(),
            url
        );
        let previous = self.0.caches.lock().unwrap().probe(&key, now_ms());
        let started = Instant::now();
        let result = match previous {
            Some(value) => value,
            None => {
                events.event(
                    "media_probe_start",
                    Some(candidate),
                    Some(&track.platform),
                    Some(quality),
                    cached,
                    None,
                    Duration::ZERO,
                );
                // 成功缓存可共享，但超时后独立启动的正式播放不能继承预取在途失败。
                let flight_key = format!("{}:{key}", options.prefetch);
                let mut receiver = {
                    let mut caches = self.0.caches.lock().unwrap();
                    if let Some((_, receiver)) = caches.inflight.get(&flight_key) {
                        receiver.clone()
                    } else {
                        let generation = caches.generation;
                        let (sender, receiver) = tokio::sync::watch::channel(None);
                        caches
                            .inflight
                            .insert(flight_key.clone(), (generation, receiver.clone()));
                        let playback = self.clone();
                        let probe = playback.0.probe.clone();
                        let url = url.to_owned();
                        let candidate = candidate.clone();
                        let track = track.clone();
                        let options_fingerprint = options.fingerprint.clone();
                        let prefetch = options.prefetch;
                        let caches_ref = Arc::clone(&playback.0.caches);
                        tokio::spawn(async move {
                            let _guard = ProbeFlightGuard {
                                caches: caches_ref,
                                key: flight_key,
                                generation,
                            };
                            let value = probe
                                .inspect(&url, &candidate, &track, quality, direct)
                                .await;
                            // 预取失败不能留下会被正式播放继承的失败探测结论。
                            if playback.fingerprint() == options_fingerprint
                                && (!prefetch || value.is_ok())
                            {
                                let mut caches = playback.0.caches.lock().unwrap();
                                if caches.generation == generation {
                                    caches.put_probe(key.clone(), value.clone(), now_ms());
                                }
                            }
                            let _ = sender.send(Some(value));
                        });
                        receiver
                    }
                };
                loop {
                    if let Some(value) = receiver.borrow().clone() {
                        break value;
                    }
                    if receiver.changed().await.is_err() {
                        break Err(ProbeError::Busy);
                    }
                }
            }
        };
        events.event(
            "media_probe",
            Some(candidate),
            Some(&track.platform),
            Some(quality),
            cached,
            result.as_ref().err().map(ProbeError::category),
            started.elapsed(),
        );
        // 评分由 attempt_inner 的新取链闭环处理，缓存探测（含过期）不罚源。
        if let Err(ProbeError::Status {
            status: 429,
            retry_ms,
        }) = &result
            && !options.prefetch
        {
            self.0
                .sources
                .backoff_media(candidate, &track.platform, *retry_ms);
        }
        result
    }

    pub(super) async fn cache_selected(
        &self,
        selected: &Selected,
        requested: Quality,
        options: &Options,
    ) {
        let Some(ttl) = cache_ttl(
            options.ttl,
            requested,
            selected.quality,
            &selected.track.platform,
            selected.candidate.role,
        ) else {
            return;
        };
        let now = now_ms();
        let extra = (requested != selected.cache_quality).then_some(requested);
        for quality in std::iter::once(selected.cache_quality).chain(extra) {
            let value = PlaybackUrl {
                quality,
                expires_at: ttl.map_or(0, |ttl| now.saturating_add(ttl)),
                ..selected.cache_entry()
            };
            if let Err(error) = self
                .0
                .db
                .put_playback_url(options.fingerprint.clone(), value, now)
                .await
            {
                tracing::warn!(%error,"播放直链缓存写入失败");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 只把证书有效的域名改成_https_且不动签名参数() {
        for (url, expected) in [
            (
                "http://car-er.kuwo.cn/a%2Fb/1.flac?sign=x%3D&t=1",
                Some("https://car-er.kuwo.cn/a%2Fb/1.flac?sign=x%3D&t=1"),
            ),
            (
                "HTTP://ws.stream.qqmusic.qq.com/F000.flac?vkey=1",
                Some("https://ws.stream.qqmusic.qq.com/F000.flac?vkey=1"),
            ),
            (
                "http://aqqmusic.tc.qq.com/F000.flac",
                Some("https://aqqmusic.tc.qq.com/F000.flac"),
            ),
            ("https://car-er.kuwo.cn/1.flac", None),
            ("http://car-er.kuwo.cn:8080/1.flac", None),
            ("http://other.web.nf01.sycdn.kuwo.cn/1.flac", None),
            ("http://kuwo.cn/1.flac", None),
            ("http://car-er.kuwo.cn.example/1.flac", None),
            ("http://evilkuwo.cn/1.flac", None),
            ("http://127.0.0.1/1.flac", None),
            ("不是地址", None),
        ] {
            assert_eq!(secure_url(url).as_deref(), expected, "{url}");
        }
    }

    #[tokio::test]
    async fn https_连不上才退回_http_其他结论直接采用() {
        const HTTP: &str = "http://car-er.kuwo.cn/1.flac";
        const HTTPS: &str = "https://car-er.kuwo.cn/1.flac";
        let expired = ProbeError::Status {
            status: 403,
            retry_ms: 0,
        };
        for (secure, chosen, calls) in [
            (Ok(()), HTTPS, 1),
            (Err(ProbeError::Network), HTTP, 2),
            (Err(ProbeError::Timeout), HTTP, 2),
            (Err(expired), HTTPS, 1),
            (Err(ProbeError::InvalidAudio), HTTPS, 1),
            (Err(ProbeError::Busy), HTTPS, 1),
        ] {
            let tried = Mutex::new(Vec::new());
            let (url, result) = probe_preferring_https(HTTP.into(), |url| {
                let result = if url == HTTPS { secure.clone() } else { Ok(()) };
                tried.lock().unwrap().push(url);
                std::future::ready(result)
            })
            .await;
            assert_eq!(url, chosen, "{secure:?}");
            assert_eq!(result, if calls == 2 { Ok(()) } else { secure });
            assert_eq!(*tried.lock().unwrap(), [HTTPS, HTTP][..calls]);
        }
    }

    #[tokio::test]
    async fn 未列入的域名只验证原地址() {
        let tried = Mutex::new(Vec::new());
        let (url, result) = probe_preferring_https("http://cdn.example/1".into(), |url| {
            tried.lock().unwrap().push(url);
            std::future::ready(Err::<(), _>(ProbeError::Network))
        })
        .await;
        assert_eq!(url, "http://cdn.example/1");
        assert_eq!(result, Err(ProbeError::Network));
        assert_eq!(*tried.lock().unwrap(), ["http://cdn.example/1"]);
    }
}
