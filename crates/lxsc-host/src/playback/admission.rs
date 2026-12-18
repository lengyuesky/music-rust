//! 播放请求与媒体传输的有界准入。排队 2 秒上限，退出/取消自动归还额度。

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::PlaybackError;

pub(super) struct Admission {
    global: Arc<Semaphore>,
    users: Mutex<HashMap<i64, Weak<Semaphore>>>,
    per_user: usize,
    queued: AtomicUsize,
    queue_limit: usize,
}

pub(crate) struct AdmissionPermit {
    _global: OwnedSemaphorePermit,
    _user: OwnedSemaphorePermit,
}
struct Queue<'a>(&'a AtomicUsize);
impl Drop for Queue<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Admission {
    pub(super) fn new(global: usize, queue: usize, per_user: usize) -> Self {
        Self {
            global: Arc::new(Semaphore::new(global)),
            users: Mutex::default(),
            per_user,
            queued: AtomicUsize::new(0),
            queue_limit: queue,
        }
    }
    pub(super) async fn acquire(&self, user: i64) -> Result<AdmissionPermit, PlaybackError> {
        let semaphore = {
            let mut users = self.users.lock().unwrap();
            users.retain(|_, value| value.strong_count() > 0);
            match users.get(&user).and_then(Weak::upgrade) {
                Some(value) => value,
                None => {
                    let value = Arc::new(Semaphore::new(self.per_user));
                    users.insert(user, Arc::downgrade(&value));
                    value
                }
            }
        };
        if let Ok(local) = semaphore.clone().try_acquire_owned()
            && let Ok(global) = self.global.clone().try_acquire_owned()
        {
            return Ok(AdmissionPermit {
                _global: global,
                _user: local,
            });
        }
        if self
            .queued
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < self.queue_limit).then_some(n + 1)
            })
            .is_err()
        {
            return Err(PlaybackError::busy());
        }
        let _queue = Queue(&self.queued);
        tokio::time::timeout(Duration::from_secs(2), async {
            let local = semaphore
                .acquire_owned()
                .await
                .map_err(|_| PlaybackError::busy())?;
            let global = self
                .global
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| PlaybackError::busy())?;
            Ok(AdmissionPermit {
                _global: global,
                _user: local,
            })
        })
        .await
        .map_err(|_| PlaybackError::busy())?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn 准入限额与取消后释放() {
        let gate = Admission::new(1, 0, 1);
        let permit = gate.acquire(1).await.unwrap();
        assert!(gate.acquire(2).await.is_err());
        drop(permit);
        assert!(gate.acquire(2).await.is_ok());
    }
}
