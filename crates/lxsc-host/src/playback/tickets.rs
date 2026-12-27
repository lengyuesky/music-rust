//! 30 秒一次性音频票据；失败的归属校验不消费其他插件的票据。

use http::{HeaderValue, Method};
use lxsc_proto::host::{MediaDelivery, PlaybackPurpose};
use std::{collections::HashMap, sync::Mutex, time::Duration};
use tokio::time::Instant;

use super::{PlaybackError, Selected, admission::AdmissionPermit};
use crate::{db::PlaybackLog, outbound::Response};

pub(crate) struct AudioTicket {
    pub selected: Selected,
    pub plugin_id: Option<String>,
    pub user_id: i64,
    pub method: Method,
    pub original_range: Option<HeaderValue>,
    pub original_if_range: Option<HeaderValue>,
    pub if_range: Option<HeaderValue>,
    pub delivery: MediaDelivery,
    pub purpose: PlaybackPurpose,
    pub response: Option<Response>,
    pub permit: Option<AdmissionPermit>,
    pub log: Option<PlaybackLog>,
    /// 跳转与代理首帧都从进入播放准备时算起，包含准入等待和选源。
    pub request_started: Instant,
    pub(super) redirect: Option<super::redirect::Redirect>,
    pub expires: Instant,
}
#[derive(Default)]
pub(super) struct Tickets(Mutex<HashMap<String, AudioTicket>>);
impl Tickets {
    pub(super) fn issue(&self, mut value: AudioTicket) -> Result<String, PlaybackError> {
        let now = Instant::now();
        let mut tickets = self.0.lock().unwrap();
        if tickets.len() >= 4096 {
            return Err(PlaybackError::busy());
        }
        let ticket = crate::secret::random_token(24);
        value.expires = now + Duration::from_secs(30);
        tickets.insert(ticket.clone(), value);
        Ok(ticket)
    }
    pub(super) fn consume(
        &self,
        ticket: &str,
        plugin: Option<&str>,
        user: Option<i64>,
    ) -> Option<AudioTicket> {
        let mut tickets = self.0.lock().unwrap();
        let value = tickets.get(ticket)?;
        if Instant::now() >= value.expires {
            // 交给定时回收器登记 expired，不能在拒绝消费时无声丢失诊断。
            return None;
        }
        if value.plugin_id.as_deref() != plugin || user.is_some_and(|id| id != value.user_id) {
            return None;
        }
        tickets.remove(ticket)
    }
    pub(super) fn expire(&self) -> Vec<AudioTicket> {
        let now = Instant::now();
        let mut tickets = self.0.lock().unwrap();
        let expired: Vec<_> = tickets
            .iter()
            .filter(|(_, v)| now >= v.expires)
            .map(|(k, _)| k.clone())
            .collect();
        expired
            .into_iter()
            .filter_map(|id| tickets.remove(&id))
            .collect()
    }
    #[cfg(test)]
    pub(super) fn expire_now(&self, ticket: &str) {
        self.0.lock().unwrap().get_mut(ticket).unwrap().expires = Instant::now();
    }
    pub(super) fn clear(&self) -> Vec<AudioTicket> {
        std::mem::take(&mut *self.0.lock().unwrap())
            .into_values()
            .collect()
    }
}
