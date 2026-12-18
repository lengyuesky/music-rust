//! 账号/IP 双维度失败认证限频。先预占后校验，成功释放预算，取消视为失败。

use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use sha2::{Digest, Sha256};

const WINDOW: Duration = Duration::from_secs(60);
const MAX_ENTRIES: usize = 4096;

#[derive(Default, Clone)]
pub(super) struct Limiter(Arc<Mutex<HashMap<[u8; 32], Entry>>>);

struct Entry {
    failed: u32,
    pending: u32,
    expires: Instant,
}

/// 必须结束预占；Drop 自动计一次失败，避免取消的请求泄漏额度。
pub(super) struct Permit {
    limiter: Limiter,
    keys: Vec<[u8; 32]>,
    finished: bool,
}

impl Limiter {
    pub(super) fn begin(
        &self,
        identity: &str,
        address: Option<IpAddr>,
        now: Instant,
    ) -> Result<Permit, u64> {
        let mut keys = vec![(Sha256::digest(format!("account:{identity}")).into(), 20)];
        if let Some(address) = address {
            keys.push((
                Sha256::digest(format!("ip:{}", address.to_canonical())).into(),
                60,
            ));
        }
        let mut entries = self.0.lock().expect("认证限频表不可用");
        entries.retain(|_, entry| entry.pending != 0 || now < entry.expires);
        let mut missing = 0;
        let mut retry = None;
        for (key, limit) in &keys {
            if let Some(entry) = entries.get(key) {
                if entry.failed + entry.pending >= *limit {
                    let wait = remaining_ms(entry.expires, now);
                    retry = Some(retry.map_or(wait, |old: u64| old.max(wait)));
                }
            } else {
                missing += 1;
            }
        }
        if let Some(retry) = retry {
            return Err(retry);
        }
        if entries.len() + missing > MAX_ENTRIES {
            return Err(entries
                .values()
                .map(|entry| remaining_ms(entry.expires, now))
                .min()
                .unwrap_or(60_000));
        }
        for (key, _) in &keys {
            entries
                .entry(*key)
                .or_insert(Entry {
                    failed: 0,
                    pending: 0,
                    expires: now + WINDOW,
                })
                .pending += 1;
        }
        Ok(Permit {
            limiter: self.clone(),
            keys: keys.into_iter().map(|(key, _)| key).collect(),
            finished: false,
        })
    }
}

fn remaining_ms(expires: Instant, now: Instant) -> u64 {
    u64::try_from(expires.saturating_duration_since(now).as_millis())
        .unwrap_or(60_000)
        .max(1)
}

impl Permit {
    pub(super) fn finish(mut self, success: bool) {
        self.release(success);
    }

    fn release(&mut self, success: bool) {
        if self.finished {
            return;
        }
        let mut entries = self.limiter.0.lock().expect("认证限频表不可用");
        for key in &self.keys {
            if let Some(entry) = entries.get_mut(key) {
                entry.pending -= 1;
                if !success {
                    entry.failed += 1;
                }
                if entry.pending == 0 && entry.failed == 0 {
                    entries.remove(key);
                }
            }
        }
        self.finished = true;
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.release(false);
    }
}
