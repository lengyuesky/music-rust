//! 准备播放的唯一编排服务；服务插件和网页播放器共用候选、验证、票据与诊断。

mod admission;
mod attempt;
mod cache;
mod delivery;
mod plan;
mod policy;
mod race;
mod redirect;
mod selection;
#[cfg(test)]
mod tests;
mod tickets;
mod work;

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
    time::Duration,
};

use axum::{
    Json,
    response::{IntoResponse, Response},
};
use http::{HeaderValue, Method, StatusCode, header};
use lxsc_proto::{
    ErrorCode, ErrorResponse, PluginError, Quality, Track,
    host::{
        DeliveryPreference, MediaDelivery, PlaybackMedia, PlaybackPrepareRequest,
        PlaybackPrepareResponse, PlaybackPurpose,
    },
};
use sha2::{Digest, Sha256};
use tokio::{
    sync::Mutex as AsyncMutex,
    time::{Instant, MissedTickBehavior, interval},
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::{
    catalog::Catalog,
    db::{Db, PlaybackLog, PlaybackUrl, now_ms},
    media::{
        probe::{AudioProbe, MediaInfo, ProbeError, check_content, media_request, retry_after},
        range::{ByteRange, header_text, strict_match},
    },
    outbound::{OutboundClient, RequestOptions},
    router::{ClientRequest, single_header},
    settings::{SettingsService, SourceSelection, StreamMode},
    sources::{Candidate, Sources},
};
use admission::Admission;
pub(crate) use admission::AdmissionPermit;
use cache::Caches;
use delivery::PrepareLogGuard;
pub(crate) use plan::DispatchPlan;
pub(crate) use tickets::AudioTicket;
use tickets::Tickets;
use work::{Flight, FlightMap, TraceEvents};

pub(crate) const PREPARE_LIMIT: Duration = Duration::from_secs(30);
/// 有兜底时主力与换源合计可用的时间，剩余的准备预算留给兜底。
pub(super) const NORMAL_LIMIT: Duration = Duration::from_secs(15);
pub(super) const ATTEMPT_LIMIT: Duration = Duration::from_secs(8);
pub(super) const CROSS_LIMIT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub(crate) struct PlaybackError(pub(crate) PluginError);
impl std::fmt::Display for PlaybackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}
impl std::error::Error for PlaybackError {}
impl PlaybackError {
    pub(crate) fn new(code: ErrorCode, message: &'static str) -> Self {
        Self(PluginError::new(code, message))
    }
    pub(crate) fn unavailable(reason: &'static str) -> Self {
        let mut error = PluginError::new(ErrorCode::Unavailable, "暂时没有可播放的音频");
        error.reason = Some(reason.into());
        Self(error)
    }
    pub(crate) fn busy() -> Self {
        let mut error = PluginError::new(ErrorCode::Busy, "播放请求过多，请稍后重试");
        error.retry_after_ms = Some(2000);
        Self(error)
    }
    pub(crate) fn range() -> Self {
        Self::new(
            ErrorCode::RangeNotSatisfiable,
            "下载续传范围或资源校验器不匹配，请重新下载整份文件",
        )
    }
    pub(crate) fn status(&self) -> StatusCode {
        StatusCode::from_u16(self.0.code.playback_prepare_http_status())
            .expect("播放错误码对应有效状态")
    }
    fn database(error: anyhow::Error) -> Self {
        tracing::error!(%error,"播放数据操作失败");
        Self::new(ErrorCode::Internal, "播放数据操作失败")
    }
    fn probe(error: &ProbeError) -> Self {
        match error {
            ProbeError::DecoderUnavailable => Self::unavailable("decoder_unavailable"),
            ProbeError::Busy => Self::busy(),
            ProbeError::Timeout => Self::unavailable("timeout"),
            _ => Self::unavailable("exhausted"),
        }
    }
}
impl IntoResponse for PlaybackError {
    fn into_response(self) -> Response {
        let status = self.status();
        let retry = self.0.retry_after_ms;
        let mut response = (status, Json(ErrorResponse::from(self.0))).into_response();
        if let Some(ms) = retry {
            response.headers_mut().insert(
                header::RETRY_AFTER,
                HeaderValue::from_str(&ms.div_ceil(1000).max(1).to_string()).expect("重试秒数有效"),
            );
        }
        response
    }
}

#[derive(Clone)]
pub(crate) struct Selected {
    pub track: Track,
    pub candidate: Candidate,
    pub url: String,
    pub quality: Quality,
    pub media: MediaInfo,
    pub cached: bool,
    pub created_at: i64,
    pub cache_quality: Quality,
    pub configuration: String,
    pub origin_key: String,
}
impl Selected {
    pub(crate) fn cache_entry(&self) -> PlaybackUrl {
        PlaybackUrl {
            track_id: self.track.host_id(),
            quality: self.cache_quality,
            url: self.url.clone(),
            resolved_quality: self.quality,
            instance_id: self.candidate.id.clone(),
            created_at: self.created_at,
            expires_at: 0,
            last_used_at: now_ms(),
        }
    }
    fn feedback_key(&self) -> String {
        format!(
            "{}:{}:{}:{}",
            self.configuration, self.created_at, self.candidate.id, self.url
        )
    }
}

#[derive(Clone)]
pub(super) struct Options {
    fingerprint: String,
    mode: StreamMode,
    selection: SourceSelection,
    concurrency: usize,
    ttl: i64,
    preference: DeliveryPreference,
    secure: bool,
    head: bool,
    prefetch: bool,
    normal_limit: Duration,
    gate: Arc<tokio::sync::Semaphore>,
}
impl Options {
    fn can_redirect_get(&self) -> bool {
        self.mode == StreamMode::ForceRedirect
            || (self.mode == StreamMode::Redirect && self.preference == DeliveryPreference::Auto)
    }
    pub(super) fn delivery(&self, url: &str) -> MediaDelivery {
        if self.mode == StreamMode::ForceRedirect {
            return MediaDelivery::Redirect;
        }
        if self.head
            || !self.can_redirect_get()
            || (self.secure && url::Url::parse(url).is_ok_and(|u| u.scheme() == "http"))
        {
            MediaDelivery::Proxy
        } else {
            MediaDelivery::Redirect
        }
    }
    pub(super) fn condition_key(&self, track: &Track) -> String {
        self.condition_key_for(track, self.head)
    }
    fn condition_key_for(&self, track: &Track, head: bool) -> String {
        format!(
            "{}:{:?}:{}:{}:{}",
            track.host_id(),
            self.preference,
            self.secure,
            head,
            self.fingerprint
        )
    }
    pub(super) fn platform_key(&self, platform: &str) -> String {
        format!(
            "{platform}:{:?}:{}:{}",
            self.preference, self.secure, self.head
        )
    }
}

#[derive(Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PrefetchOutcome {
    pub warmed: bool,
    pub cached: bool,
}

#[derive(serde::Serialize)]
pub(crate) struct SourceTest {
    pub track: Track,
    pub media: PlaybackMedia,
}

#[derive(Clone)]
pub(crate) struct Playback(Arc<Services>);
struct Services {
    db: Db,
    catalog: Catalog,
    sources: Sources,
    outbound: OutboundClient,
    settings: SettingsService,
    probe: AudioProbe,
    caches: Arc<Mutex<Caches>>,
    configuration: AsyncMutex<String>,
    flights: FlightMap,
    requests: Admission,
    media: Admission,
    tickets: Tickets,
    serial: AtomicI64,
    started: AtomicBool,
    stop: CancellationToken,
    tasks: TaskTracker,
}

impl Playback {
    pub(crate) fn new(
        db: Db,
        catalog: Catalog,
        sources: Sources,
        outbound: OutboundClient,
        settings: SettingsService,
    ) -> Self {
        Self(Arc::new(Services {
            db,
            catalog,
            sources,
            outbound: outbound.clone(),
            settings,
            probe: AudioProbe::new(outbound),
            caches: Arc::new(Mutex::new(Caches::default())),
            configuration: AsyncMutex::new(String::new()),
            flights: Arc::new(Mutex::new(HashMap::<String, Arc<Flight>>::new())),
            requests: Admission::new(16, 32, 4),
            media: Admission::new(32, 0, 4),
            tickets: Tickets::default(),
            serial: AtomicI64::new(0),
            started: AtomicBool::new(false),
            stop: CancellationToken::new(),
            tasks: TaskTracker::new(),
        }))
    }
    pub(crate) fn start(&self) {
        if self.0.started.swap(true, Ordering::AcqRel) {
            return;
        }
        let weak = Arc::downgrade(&self.0);
        let stop = self.0.stop.clone();
        let mut settings = self.0.settings.subscribe();
        let mut sources = self.0.sources.subscribe();
        self.0.tasks.spawn(async move {
            let mut tick=interval(Duration::from_secs(1));tick.set_missed_tick_behavior(MissedTickBehavior::Skip);let mut n=0u32;
            loop {
                tokio::select!{biased;()=stop.cancelled()=>break,_=settings.changed()=>{},_=sources.changed()=>{},_=tick.tick()=>{}};
                let Some(shared)=weak.upgrade()else{break;};let playback=Self(shared);let _=playback.sync_configuration().await;
                playback.expire_tickets().await;if n.is_multiple_of(3600){let _=playback.0.db.cleanup_playback_logs(now_ms()).await;}n=n.wrapping_add(1);
            }
        });
    }
    pub(crate) fn transmission_stop(&self) -> CancellationToken {
        self.0.stop.clone()
    }
    pub(crate) fn request_stop(&self) {
        self.0.stop.cancel();
    }
    pub(crate) async fn shutdown(&self) {
        self.request_stop();
        for ticket in self.0.tickets.clear() {
            self.finish_ticket(ticket, "interrupted", None, "shutdown")
                .await;
        }
        self.0.tasks.close();
        self.0.tasks.wait().await;
    }
    fn fingerprint(&self) -> String {
        let values = self.0.settings.snapshot();
        let mut hash = Sha256::new();
        hash.update(self.0.sources.cache_key());
        hash.update(format!(
            "v2:{:?}:{}:{}:{:?}:{}",
            values.source_selection,
            values.source_concurrency,
            values.url_cache_ttl,
            values.stream_mode,
            values.network_allow_private
        ));
        hex::encode(hash.finalize())
    }
    async fn sync_configuration(&self) -> Result<String, PlaybackError> {
        let mut current = self.0.configuration.lock().await;
        let next = self.fingerprint();
        if *current != next {
            self.0
                .db
                .reset_playback_urls(next.clone())
                .await
                .map_err(PlaybackError::database)?;
            self.0.caches.lock().unwrap().clear();
            *current = next.clone();
        }
        Ok(next)
    }
    fn options(
        &self,
        request: &PlaybackPrepareRequest,
        context: &ClientRequest,
        fingerprint: String,
    ) -> Options {
        let values = self.0.settings.snapshot();
        Options {
            fingerprint,
            mode: values.stream_mode,
            selection: values.source_selection,
            concurrency: values.source_concurrency as usize,
            ttl: values.url_cache_ttl,
            preference: request.delivery,
            secure: context.secure,
            // 强制跳转时两种方法使用相同的选源与验音条件，原方法仍分别绑定各自的票据。
            head: context.method == Method::HEAD && values.stream_mode != StreamMode::ForceRedirect,
            prefetch: false,
            normal_limit: NORMAL_LIMIT,
            gate: Arc::new(tokio::sync::Semaphore::new(
                values.source_concurrency as usize,
            )),
        }
    }
    fn next_serial(&self) -> i64 {
        let now = now_ms();
        self.0
            .serial
            .try_update(Ordering::AcqRel, Ordering::Acquire, |previous| {
                Some(now.max(previous.saturating_add(1)))
            })
            .expect("序号更新不会拒绝")
            .saturating_add(1)
            .max(now)
    }

    pub(crate) async fn prefetch(
        &self,
        user_id: i64,
        track_id: String,
        quality: Option<Quality>,
        _context: Arc<ClientRequest>,
    ) -> Result<PrefetchOutcome, PlaybackError> {
        if user_id <= 0
            || track_id.trim().is_empty()
            || track_id.len() > 256
            || crate::catalog::ids::parse_track_id(&track_id).is_err()
        {
            return Err(PlaybackError::new(
                ErrorCode::BadRequest,
                "曲目 ID 格式无效",
            ));
        }
        if self.0.stop.is_cancelled() {
            return Err(PlaybackError::busy());
        }
        let values = self.0.settings.snapshot();
        if values.url_cache_ttl == 0 {
            return Ok(PrefetchOutcome {
                warmed: false,
                cached: false,
            });
        }
        tokio::time::timeout(Duration::from_secs(12), async {
            let _request = self.0.requests.acquire(user_id).await?;
            let user = self
                .0
                .db
                .user(user_id)
                .await
                .map_err(PlaybackError::database)?
                .ok_or_else(|| PlaybackError::new(ErrorCode::NotFound, "用户不存在"))?;
            let quality = quality.unwrap_or(user.quality);
            let track = self
                .0
                .catalog
                .track(&track_id, false)
                .await
                .map_err(|error| {
                    let protocol = error.protocol();
                    if protocol.code == ErrorCode::BadRequest {
                        PlaybackError(protocol)
                    } else if protocol.code == ErrorCode::Busy {
                        PlaybackError::busy()
                    } else {
                        PlaybackError::new(ErrorCode::NotFound, "曲目不存在或查不到元数据")
                    }
                })?;
            self.0.sources.ensure_platform(&track.platform).await;
            let fingerprint = self.sync_configuration().await?;
            let options = Options {
                fingerprint,
                mode: values.stream_mode,
                selection: values.source_selection,
                concurrency: 1,
                ttl: values.url_cache_ttl,
                preference: DeliveryPreference::Auto,
                secure: false,
                head: false,
                prefetch: true,
                normal_limit: NORMAL_LIMIT,
                gate: Arc::new(tokio::sync::Semaphore::new(1)),
            };
            let selected = self
                .resolve_shared(track, quality, options, TraceEvents::default())
                .await?;
            Ok(PrefetchOutcome {
                warmed: true,
                cached: selected.cached,
            })
        })
        .await
        .unwrap_or_else(|_| Err(PlaybackError::unavailable("timeout")))
    }

    pub(crate) async fn prepare(
        &self,
        request: PlaybackPrepareRequest,
        plugin: Option<&str>,
        context: Arc<ClientRequest>,
    ) -> Result<PlaybackPrepareResponse, PlaybackError> {
        validate_prepare(&request, &context)?;
        let deadline = Instant::now() + PREPARE_LIMIT;
        tokio::time::timeout_at(
            deadline,
            self.prepare_request(request, plugin, context, deadline),
        )
        .await
        .map_err(|_| PlaybackError::unavailable("timeout"))?
    }

    async fn prepare_request(
        &self,
        request: PlaybackPrepareRequest,
        plugin: Option<&str>,
        context: Arc<ClientRequest>,
        deadline: Instant,
    ) -> Result<PlaybackPrepareResponse, PlaybackError> {
        let request_started = Instant::now();
        if self.0.stop.is_cancelled() {
            return Err(PlaybackError::busy());
        }
        let _request = self.0.requests.acquire(request.user_id).await?;
        let user = self
            .0
            .db
            .user(request.user_id)
            .await
            .map_err(PlaybackError::database)?
            .ok_or_else(|| PlaybackError::new(ErrorCode::NotFound, "用户不存在"))?;
        let quality = request.quality.unwrap_or(user.quality);
        let started = now_ms();
        let mut log = request.record.then(|| PlaybackLog {
            id: 0,
            user_id: Some(user.id),
            plugin_id: plugin.map(str::to_owned),
            client: Some(crate::sources::statistics_text(&request.client.name, 64)),
            playback_key: crate::secret::random_token(16),
            track_id: request.track_id.clone(),
            resolved_track_id: None,
            instance_id: None,
            instance_name: None,
            requested_quality: Some(quality.to_string()),
            quality: None,
            delivery: None,
            outcome: Some("preparing".into()),
            status: None,
            cached: false,
            started_at: started,
            updated_at: started,
        });
        if let Some(value) = log.take() {
            log = self.begin_log(value).await;
        }
        let events = TraceEvents::default();
        let mut guard = PrepareLogGuard {
            service: self.clone(),
            log: log.clone(),
            events: events.clone(),
            deadline,
        };
        let result = self
            .prepare_inner(
                &request,
                context.clone(),
                quality,
                events.clone(),
                log.as_ref().map(|log| log.id),
                request_started,
            )
            .await;
        match result {
            Ok((selected, delivery, response, permit, if_range, redirect)) => {
                if let Some(value) = log.as_mut() {
                    value.resolved_track_id = Some(selected.track.host_id());
                    value.instance_id = Some(selected.candidate.id.clone());
                    value.instance_name = Some(selected.candidate.name.clone());
                    value.quality = Some(selected.quality.to_string());
                    value.delivery = Some(delivery_name(delivery).into());
                    value.outcome = Some("prepared".into());
                    value.status = Some("200".into());
                    value.cached = selected.cached;
                    value.updated_at = now_ms();
                    self.save_log(value.clone(), events.drain()).await;
                }
                let media = PlaybackMedia {
                    delivery,
                    quality: selected.quality,
                    content_type: selected.media.content_type.clone(),
                    length: selected.media.length,
                    etag: selected.media.etag.clone(),
                    last_modified: selected.media.last_modified.clone(),
                    digest: selected.media.digest.clone(),
                };
                let track = selected.track.clone().without_extra();
                let ticket = AudioTicket {
                    selected,
                    plugin_id: plugin.map(str::to_owned),
                    user_id: user.id,
                    method: context.method.clone(),
                    original_range: context.headers.get(header::RANGE).cloned(),
                    original_if_range: context.headers.get(header::IF_RANGE).cloned(),
                    if_range,
                    delivery,
                    purpose: request.purpose,
                    response,
                    permit,
                    log: log.clone(),
                    request_started,
                    redirect,
                    expires: Instant::now() + Duration::from_secs(30),
                };
                self.expire_tickets().await;
                match self.0.tickets.issue(ticket) {
                    Ok(ticket) => {
                        guard.log = None;
                        Ok(PlaybackPrepareResponse {
                            ticket,
                            track,
                            media,
                        })
                    }
                    Err(error) => {
                        self.failed_prepare(log, &error, events.drain()).await;
                        guard.log = None;
                        Err(error)
                    }
                }
            }
            Err(error) => {
                self.failed_prepare(log, &error, events.drain()).await;
                guard.log = None;
                Err(error)
            }
        }
    }

    async fn prepare_inner(
        &self,
        request: &PlaybackPrepareRequest,
        context: Arc<ClientRequest>,
        quality: Quality,
        events: TraceEvents,
        log_id: Option<i64>,
        request_started: Instant,
    ) -> Result<
        (
            Selected,
            MediaDelivery,
            Option<crate::outbound::Response>,
            Option<AdmissionPermit>,
            Option<HeaderValue>,
            Option<redirect::Redirect>,
        ),
        PlaybackError,
    > {
        let metadata_started = Instant::now();
        let track = self
            .0
            .catalog
            .track(&request.track_id, false)
            .await
            .map_err(|error| {
                let protocol = error.protocol();
                if protocol.code == ErrorCode::Busy {
                    PlaybackError::busy()
                } else if protocol.code == ErrorCode::BadRequest {
                    PlaybackError(protocol)
                } else {
                    PlaybackError::new(ErrorCode::NotFound, "曲目不存在或查不到元数据")
                }
            });
        events.event(
            "metadata",
            None,
            None,
            Some(quality),
            false,
            track.as_ref().err().map(|e| e.0.code.as_str()),
            metadata_started.elapsed(),
        );
        if let Some(id) = log_id
            && let Err(error) = self
                .0
                .db
                .append_playback_events(id, events.drain(), now_ms())
                .await
        {
            tracing::warn!(%error,"播放元数据阶段诊断保存失败");
        }
        let track = track?;
        self.0.sources.ensure_platform(&track.platform).await;
        let fingerprint = self.sync_configuration().await?;
        let options = self.options(request, &context, fingerprint);
        let if_range = effective_if_range(request, &context)?;
        let range = context
            .headers
            .get(header::RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(ByteRange::parse);
        if request.purpose == PlaybackPurpose::Download
            && context.headers.contains_key(header::RANGE)
            && range.is_none()
        {
            return Err(PlaybackError::range());
        }
        let from_start = context.method == Method::GET
            && if_range.is_none()
            && (!context.headers.contains_key(header::RANGE)
                || matches!(
                    range,
                    Some(ByteRange::From {
                        start: 0,
                        end: None
                    })
                ));
        let mut redirect =
            self.redirect_session(request, &context, &track, quality, &options, from_start);
        let mut selected = if let Some(session) = &redirect
            && let Some(resumed) = self
                .resume_redirect(session, &track, &options, &events)
                .await?
        {
            resumed
        } else {
            self.resolve_shared(track, quality, options.clone(), events.clone())
                .await?
        };
        let delivery = options.delivery(&selected.url);
        if request.purpose == PlaybackPurpose::Download
            && delivery == MediaDelivery::Redirect
            && range.is_some_and(|range| !range.redirect_safe(selected.media.length))
        {
            return Err(PlaybackError::range());
        }
        if delivery == MediaDelivery::Redirect
            && request.purpose == PlaybackPurpose::Stream
            && context.method == Method::GET
        {
            events.extend(vec![crate::db::PlaybackEvent {
                at: now_ms(),
                stage: if from_start {
                    "redirect_start"
                } else {
                    "redirect_range"
                }
                .into(),
                ..Default::default()
            }]);
            if let Some(session) = &mut redirect
                && from_start
            {
                selected = self
                    .retry_redirect(session, selected, &options, &events, request_started)
                    .await;
            } else if !range.is_some_and(|range| match range {
                ByteRange::From { start, .. } => {
                    start > 0 && selected.media.length.is_none_or(|len| start < len)
                }
                ByteRange::Suffix(count) => selected.media.length.is_some_and(|len| count < len),
            }) {
                // 首段探测与已知越界的分段都不能作为续读依据。
                redirect = None;
            }
        } else {
            redirect = None;
        }
        let mut response = None;
        let mut permit = None;
        if delivery == MediaDelivery::Proxy {
            permit = Some(self.0.media.acquire(request.user_id).await?);
            let started = Instant::now();
            let opened = self
                .open_proxy(&selected, &context, if_range.as_ref(), request.purpose)
                .await;
            events.event(
                "proxy_response",
                Some(&selected.candidate),
                Some(&selected.track.platform),
                Some(selected.quality),
                selected.cached,
                opened.as_ref().err().map(|e| e.0.code.as_str()),
                started.elapsed(),
            );
            match opened {
                Ok(value) => response = Some(value),
                Err(error) => {
                    if error.0.code != ErrorCode::RangeNotSatisfiable {
                        self.report_failure(&selected, "proxy_response").await;
                    }
                    return Err(error);
                }
            }
        }
        if request.record {
            // 只长期保存元数据；收听历史与统计由 H5 的明确上报负责。
            let mut ids = vec![request.track_id.clone()];
            if selected.track.host_id() != request.track_id {
                ids.push(selected.track.host_id());
            }
            if let Err(error) = self.0.catalog.ensure_tracks(&ids).await {
                tracing::warn!(code=%error.protocol().code,"播放曲目元数据持久化失败");
            }
        }
        Ok((selected, delivery, response, permit, if_range, redirect))
    }

    pub(crate) async fn open_proxy(
        &self,
        selected: &Selected,
        context: &ClientRequest,
        if_range: Option<&HeaderValue>,
        purpose: PlaybackPurpose,
    ) -> Result<crate::outbound::Response, PlaybackError> {
        let mut request = media_request(&selected.url, &selected.track.platform, false)
            .map_err(|e| PlaybackError::probe(&e))?;
        if let Some(range) = context.headers.get(header::RANGE) {
            request.headers_mut().insert(header::RANGE, range.clone());
        }
        if let Some(value) = if_range {
            request
                .headers_mut()
                .insert(header::IF_RANGE, value.clone());
        }
        let mut response = self
            .0
            .outbound
            .execute(
                request,
                RequestOptions {
                    max_body_bytes: None,
                    total_timeout: None,
                    timeouts: crate::outbound::Timeouts {
                        response_headers: Some(Duration::from_secs(3)),
                        ..Default::default()
                    },
                    ..RequestOptions::default()
                },
            )
            .await
            .map_err(|_| PlaybackError::unavailable("exhausted"))?;
        if response.status == StatusCode::RANGE_NOT_SATISFIABLE {
            return Ok(response);
        }
        if response.status == StatusCode::TOO_MANY_REQUESTS {
            self.0.sources.backoff_media(
                &selected.candidate,
                &selected.track.platform,
                retry_after(&response.headers),
            );
        }
        if !matches!(
            response.status,
            StatusCode::OK | StatusCode::PARTIAL_CONTENT
        ) || check_content(&response.headers).is_err()
        {
            return Err(PlaybackError::unavailable("exhausted"));
        }
        // 先区分上游失败和客户端续传不匹配，429/5xx 不能被误报为客户端 416。
        if purpose == PlaybackPurpose::Download {
            let range = context
                .headers
                .get(header::RANGE)
                .and_then(|value| value.to_str().ok())
                .and_then(ByteRange::parse);
            if !strict_match(
                range,
                if_range.and_then(|value| value.to_str().ok()),
                response.status,
                &response.headers,
            ) {
                return Err(PlaybackError::range());
            }
        }
        response.headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_str(&selected.media.content_type)
                .map_err(|_| PlaybackError::unavailable("exhausted"))?,
        );
        // 文件身份若已经明确改变，严格下载不能追加到旧文件。
        if purpose == PlaybackPurpose::Download
            && selected.media.etag.as_deref().is_some_and(|etag| {
                header_text(&response.headers, header::ETAG.as_str()).is_some_and(|new| new != etag)
            })
        {
            return Err(PlaybackError::range());
        }
        Ok(response)
    }
}

fn validate_prepare(
    request: &PlaybackPrepareRequest,
    context: &ClientRequest,
) -> Result<(), PlaybackError> {
    if request.user_id <= 0
        || request.track_id.len() > 256
        || request.client.name.trim().is_empty()
        || request.client.name.len() > 256
        || request
            .client
            .session
            .as_ref()
            .is_some_and(|s| s.len() > 128)
    {
        return Err(PlaybackError::new(
            ErrorCode::BadRequest,
            "播放准备入参不合法",
        ));
    }
    if !matches!(context.method, Method::GET | Method::HEAD) {
        return Err(PlaybackError::new(
            ErrorCode::BadRequest,
            "音频交付仅支持 GET 与 HEAD",
        ));
    }
    for name in [header::RANGE.as_str(), header::IF_RANGE.as_str()] {
        if single_header(&context.headers, name).is_err() {
            return Err(PlaybackError::new(
                ErrorCode::BadRequest,
                "Range 与 If-Range 不能重复",
            ));
        }
    }
    Ok(())
}
fn effective_if_range(
    request: &PlaybackPrepareRequest,
    context: &ClientRequest,
) -> Result<Option<HeaderValue>, PlaybackError> {
    match request.if_range.as_deref() {
        Some("") => Ok(None),
        Some(value) => HeaderValue::from_str(value)
            .map(Some)
            .map_err(|_| PlaybackError::new(ErrorCode::BadRequest, "ifRange 不是有效 HTTP 头值")),
        None => Ok(context.headers.get(header::IF_RANGE).cloned()),
    }
}
pub(crate) fn delivery_name(delivery: MediaDelivery) -> &'static str {
    match delivery {
        MediaDelivery::Redirect => "redirect",
        MediaDelivery::Proxy => "proxy",
    }
}
