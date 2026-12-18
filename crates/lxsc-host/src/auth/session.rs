//! 有界的内存 Web 会话，重启丢失；只存令牌摘要和 credentialVersion，不存口令。

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use lxsc_proto::host::User;
use sha2::{Digest, Sha256};

use crate::secret::random_token;

pub(crate) const COOKIE_NAME: &str = "lxsc_session";
pub(crate) const SESSION_SECONDS: u64 = 7 * 24 * 3600;
const MAX_PER_USER: usize = 10;
const MAX_SESSIONS: usize = 4096;

#[derive(Default)]
pub(super) struct Sessions(Mutex<HashMap<[u8; 32], Session>>);

#[derive(Clone)]
pub(super) struct Session {
    pub(super) user_id: i64,
    pub(super) credential_version: String,
    expires: Instant,
}

impl Sessions {
    pub(super) fn start(&self, user: &User, now: Instant) -> String {
        let mut sessions = self.0.lock().expect("Web 会话表不可用");
        sessions.retain(|_, session| now < session.expires);
        evict(&mut sessions, Some(user.id), MAX_PER_USER);
        evict(&mut sessions, None, MAX_SESSIONS);
        let token = random_token(24);
        sessions.insert(
            Sha256::digest(&token).into(),
            Session {
                user_id: user.id,
                credential_version: user.credential_version.clone(),
                expires: now + Duration::from_secs(SESSION_SECONDS),
            },
        );
        token
    }

    pub(super) fn get(&self, token: &str, now: Instant) -> Option<Session> {
        // 固定形状避免无效 Cookie 为内存表制造不必要的工作。
        if token.len() != 48 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let key: [u8; 32] = Sha256::digest(token).into();
        let mut sessions = self.0.lock().expect("Web 会话表不可用");
        if sessions
            .get(&key)
            .is_some_and(|session| now >= session.expires)
        {
            sessions.remove(&key);
        }
        sessions.get(&key).cloned()
    }

    pub(super) fn end(&self, token: &str) {
        let key: [u8; 32] = Sha256::digest(token).into();
        self.0.lock().expect("Web 会话表不可用").remove(&key);
    }

    pub(super) fn revoke_user(&self, user_id: i64) {
        self.0
            .lock()
            .expect("Web 会话表不可用")
            .retain(|_, session| session.user_id != user_id);
    }
}

fn evict(sessions: &mut HashMap<[u8; 32], Session>, user_id: Option<i64>, limit: usize) {
    let matching: Vec<_> = sessions
        .iter()
        .filter(|(_, session)| user_id.is_none_or(|id| session.user_id == id))
        .collect();
    if matching.len() >= limit
        && let Some((key, _)) = matching
            .into_iter()
            .min_by_key(|(_, session)| session.expires)
    {
        let key = *key;
        sessions.remove(&key);
    }
}
