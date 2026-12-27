//! 播放票据消费、交付收尾与准备诊断日志。

use std::time::Duration;

use http::StatusCode;
use tokio::{task::JoinHandle, time::Instant};

use super::work::TraceEvents;
use super::{AudioTicket, Playback, PlaybackError, Selected};
use crate::db::{PlaybackEvent, PlaybackLog, now_ms};

fn delivery_event(
    selected: &Selected,
    status: StatusCode,
    stage: &str,
    error: Option<&str>,
    elapsed: Duration,
) -> PlaybackEvent {
    PlaybackEvent {
        at: now_ms(),
        stage: stage.into(),
        instance_id: Some(selected.candidate.id.clone()),
        platform: Some(selected.track.platform.clone()),
        quality: Some(selected.quality.to_string()),
        status: Some(status.as_u16().to_string()),
        cached: selected.cached,
        error: error.map(str::to_owned),
        elapsed_ms: Some(elapsed.as_millis().min(i64::MAX as u128) as i64),
        ..Default::default()
    }
}

impl Playback {
    pub(crate) fn consume_ticket(
        &self,
        ticket: &str,
        plugin: Option<&str>,
        user: Option<i64>,
    ) -> Option<AudioTicket> {
        self.0.tickets.consume(ticket, plugin, user)
    }
    pub(super) async fn expire_tickets(&self) {
        for ticket in self.0.tickets.expire() {
            self.finish_ticket(ticket, "expired", None, "ticket_expired")
                .await;
        }
    }
    pub(super) async fn finish_ticket(
        &self,
        ticket: AudioTicket,
        outcome: &str,
        status: Option<StatusCode>,
        stage: &str,
    ) {
        if let Some(mut log) = ticket.log {
            log.outcome = Some(outcome.into());
            log.status = status.map(|s| s.as_u16().to_string());
            log.updated_at = now_ms();
            self.save_log(
                log,
                vec![PlaybackEvent {
                    at: now_ms(),
                    stage: stage.into(),
                    status: status.map(|s| s.as_u16().to_string()),
                    ..Default::default()
                }],
            )
            .await;
        }
    }

    pub(crate) async fn finish_redirect(&self, ticket: AudioTicket, built: bool) {
        self.finish_delivery(
            ticket.log,
            &ticket.selected,
            if built { "success" } else { "failed" },
            if built {
                StatusCode::FOUND
            } else {
                StatusCode::BAD_GATEWAY
            },
            "redirect",
            (!built).then_some("invalid_response"),
            ticket.request_started.elapsed(),
        )
        .await;
        if built && let Some(redirect) = ticket.redirect {
            redirect.delivered(&ticket.selected, ticket.request_started);
        }
    }
    // 保留交付结果、HTTP 状态和诊断阶段的独立类型，统一更新日志及最终事件。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn finish_delivery(
        &self,
        log: Option<PlaybackLog>,
        selected: &Selected,
        outcome: &str,
        status: StatusCode,
        stage: &str,
        error: Option<&str>,
        elapsed: Duration,
    ) {
        if let Some(mut log) = log {
            log.delivery = Some(
                if stage == "redirect" {
                    "redirect"
                } else {
                    "proxy"
                }
                .into(),
            );
            log.outcome = Some(outcome.into());
            log.status = Some(status.as_u16().to_string());
            log.updated_at = now_ms();
            let event = delivery_event(selected, status, stage, error, elapsed);
            self.save_log(log, vec![event]).await;
        }
    }

    pub(crate) fn spawn_first_frame_log(
        &self,
        log_id: i64,
        selected: &Selected,
        status: StatusCode,
        elapsed: Duration,
    ) -> JoinHandle<()> {
        let event = delivery_event(selected, status, "proxy_first_frame", None, elapsed);
        let db = self.0.db.clone();
        self.0.tasks.spawn(async move {
            let at = event.at;
            if let Err(error) = db.append_playback_events(log_id, vec![event], at).await {
                tracing::warn!(%error,"代理首帧诊断保存失败");
            }
        })
    }

    pub(super) async fn failed_prepare(
        &self,
        mut log: Option<PlaybackLog>,
        error: &PlaybackError,
        mut events: Vec<PlaybackEvent>,
    ) {
        if let Some(log) = log.as_mut() {
            log.outcome = Some("failed".into());
            log.status = Some(error.status().as_u16().to_string());
            log.updated_at = now_ms();
            events.push(PlaybackEvent {
                at: now_ms(),
                stage: "prepare".into(),
                error: Some(
                    error
                        .0
                        .reason
                        .as_deref()
                        .unwrap_or(error.0.code.as_str())
                        .into(),
                ),
                status: Some(error.status().as_u16().to_string()),
                ..Default::default()
            });
            self.save_log(log.clone(), events).await;
        }
    }
    pub(super) async fn begin_log(&self, mut log: PlaybackLog) -> Option<PlaybackLog> {
        let (send, receive) = tokio::sync::oneshot::channel();
        let service = self.clone();
        self.0.tasks.spawn(async move {
            match service.0.db.begin_playback_log(log.clone()).await {
                Ok(id) => {
                    log.id = id;
                    if send.send(Some(log.clone())).is_err() {
                        log.outcome = Some("interrupted".into());
                        log.updated_at = now_ms();
                        service
                            .save_log(
                                log,
                                vec![PlaybackEvent {
                                    at: now_ms(),
                                    stage: "prepare".into(),
                                    error: Some("cancelled".into()),
                                    ..Default::default()
                                }],
                            )
                            .await;
                    }
                }
                Err(error) => {
                    tracing::warn!(%error,"播放日志写入失败，不阻断播放");
                    let _ = send.send(None);
                }
            }
        });
        receive.await.unwrap_or(None)
    }

    pub(super) async fn save_log(&self, log: PlaybackLog, events: Vec<PlaybackEvent>) {
        if let Err(error) = self.0.db.update_playback_log(log, events).await {
            tracing::warn!(%error,"播放诊断保存失败");
        }
    }

    // Body 的同步 Drop 只能投递有类型的交付事实；异步持久化统一在跟踪任务中完成。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn_feedback(
        &self,
        selected: Selected,
        log: Option<PlaybackLog>,
        first_frame_log: Option<JoinHandle<()>>,
        outcome: &'static str,
        status: StatusCode,
        error: Option<&'static str>,
        upstream_failed: bool,
        elapsed: Duration,
    ) {
        let service = self.clone();
        self.0.tasks.spawn(async move {
            if upstream_failed {
                service.report_failure(&selected, "proxy_copy").await;
            }
            // 首帧也可能是末帧。只在后台等待写入，保证同毫秒的事件顺序。
            if let Some(task) = first_frame_log {
                let _ = task.await;
            }
            service
                .finish_delivery(
                    log,
                    &selected,
                    outcome,
                    status,
                    "proxy_copy",
                    error,
                    elapsed,
                )
                .await;
        });
    }
    pub(crate) async fn report_failure(&self, selected: &Selected, _stage: &str) {
        self.0
            .caches
            .lock()
            .unwrap()
            .substitutes
            .remove(&selected.origin_key);
        self.0
            .caches
            .lock()
            .unwrap()
            .probes
            .retain(|_, (_, probe)| {
                !probe
                    .as_ref()
                    .is_ok_and(|media| media.digest == selected.media.digest)
            });
        let _ = self
            .0
            .db
            .invalidate_playback_url(selected.configuration.clone(), selected.cache_entry())
            .await;
        if self.fingerprint() == selected.configuration
            && self
                .0
                .caches
                .lock()
                .unwrap()
                .feedback(selected.feedback_key(), false)
        {
            self.0
                .sources
                .report_media(&selected.candidate, &selected.track.platform, false, -1);
        }
    }
}

pub(super) struct PrepareLogGuard {
    pub(super) service: Playback,
    pub(super) log: Option<PlaybackLog>,
    pub(super) events: TraceEvents,
    pub(super) deadline: Instant,
}
impl Drop for PrepareLogGuard {
    fn drop(&mut self) {
        if let Some(mut log) = self.log.take() {
            let timed_out = Instant::now() >= self.deadline;
            log.outcome = Some(if timed_out { "failed" } else { "interrupted" }.into());
            if timed_out {
                log.status = Some("502".into());
            }
            log.updated_at = now_ms();
            let service = self.service.clone();
            let mut events = self.events.drain();
            events.push(PlaybackEvent {
                at: now_ms(),
                stage: "prepare".into(),
                error: Some(if timed_out { "timeout" } else { "cancelled" }.into()),
                ..Default::default()
            });
            self.service.0.tasks.spawn(async move {
                service.save_log(log, events).await;
            });
        }
    }
}
