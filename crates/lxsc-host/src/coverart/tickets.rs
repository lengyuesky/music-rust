//! 插件绑定的一次性封面票据，默认有效期 30 秒；只保存有界目标，不保存图片正文。

use std::{collections::HashMap, sync::Mutex, time::Duration};

use lxsc_proto::host::CoverPrepareRequest;
use tokio::time::Instant;

use crate::secret::random_token;

use super::CoverError;

const MAX_TICKETS: usize = 2048;
const MAX_PLUGIN_TICKETS: usize = 256;
const TICKET_TTL: Duration = Duration::from_secs(30);

struct Ticket {
    plugin_id: String,
    request: CoverPrepareRequest,
    expires: Instant,
}

pub(crate) struct TicketStore {
    tickets: Mutex<HashMap<String, Ticket>>,
    ttl: Duration,
}

impl Default for TicketStore {
    fn default() -> Self {
        Self {
            tickets: Mutex::default(),
            ttl: TICKET_TTL,
        }
    }
}

impl TicketStore {
    pub(crate) fn issue(
        &self,
        plugin_id: &str,
        request: CoverPrepareRequest,
    ) -> Result<String, CoverError> {
        let mut tickets = self.tickets.lock().map_err(|_| CoverError::Busy)?;
        tickets.retain(|_, ticket| Instant::now() < ticket.expires);
        if tickets.len() >= MAX_TICKETS
            || tickets
                .values()
                .filter(|ticket| ticket.plugin_id == plugin_id)
                .count()
                >= MAX_PLUGIN_TICKETS
        {
            return Err(CoverError::Busy);
        }
        let key = loop {
            let key = random_token(32);
            if !tickets.contains_key(&key) {
                break key;
            }
        };
        tickets.insert(
            key.clone(),
            Ticket {
                plugin_id: plugin_id.into(),
                request,
                expires: Instant::now() + self.ttl,
            },
        );
        Ok(key)
    }

    pub(crate) fn consume(
        &self,
        plugin_id: &str,
        key: &str,
    ) -> Result<CoverPrepareRequest, CoverError> {
        let mut tickets = self.tickets.lock().map_err(|_| CoverError::InvalidTicket)?;
        let ticket = tickets.get(key).ok_or(CoverError::InvalidTicket)?;
        if Instant::now() >= ticket.expires {
            tickets.remove(key);
            return Err(CoverError::InvalidTicket);
        }
        // 错误的插件不能消费别人的有效票据；对外不区分不存在、过期或归属错误。
        if ticket.plugin_id != plugin_id {
            return Err(CoverError::InvalidTicket);
        }
        Ok(tickets.remove(key).expect("同一锁内已找到票据").request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lxsc_proto::host::CoverTarget;

    fn request() -> CoverPrepareRequest {
        CoverPrepareRequest {
            user_id: 1,
            target: CoverTarget::Track {
                track_id: "tr-wy-test".into(),
            },
            size: Some(300),
        }
    }

    #[test]
    fn 票据只能由申请插件消费一次() {
        let store = TicketStore::default();
        let request = request();
        let key = store.issue("one", request.clone()).unwrap();
        assert!(matches!(
            store.consume("two", &key),
            Err(CoverError::InvalidTicket)
        ));
        assert_eq!(store.consume("one", &key).unwrap(), request);
        assert!(matches!(
            store.consume("one", &key),
            Err(CoverError::InvalidTicket)
        ));
    }

    #[tokio::test]
    async fn 票据到期后不能消费() {
        let store = TicketStore {
            tickets: Mutex::default(),
            ttl: Duration::from_millis(10),
        };
        let key = store.issue("one", request()).unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(matches!(
            store.consume("one", &key),
            Err(CoverError::InvalidTicket)
        ));
    }
}
