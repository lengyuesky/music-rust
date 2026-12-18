//! 有界准入：调用请求与实际上游工作分开计数，避免缓存合并后的等待者占用上游名额。

use std::{sync::Arc, time::Duration};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::{CatalogError, CatalogResult};

#[derive(Clone)]
pub(crate) struct Gate {
    active: Arc<Semaphore>,
    total: Arc<Semaphore>,
    capacity: usize,
}

pub(crate) struct Reservation {
    gate: Gate,
    total: OwnedSemaphorePermit,
}

pub(crate) struct Permit {
    _active: OwnedSemaphorePermit,
    _total: OwnedSemaphorePermit,
}

impl Reservation {
    pub(crate) async fn wait(self) -> CatalogResult<Permit> {
        self.wait_for(Duration::from_secs(2)).await
    }

    pub(crate) async fn wait_for(self, deadline: Duration) -> CatalogResult<Permit> {
        let active = tokio::time::timeout(deadline, self.gate.active.clone().acquire_owned())
            .await
            .map_err(|_| CatalogError::busy())?
            .map_err(|_| CatalogError::cancelled())?;
        Ok(Permit {
            _active: active,
            _total: self.total,
        })
    }
}

impl Gate {
    pub(crate) fn new(active: usize, queued: usize) -> Self {
        Self {
            active: Arc::new(Semaphore::new(active)),
            total: Arc::new(Semaphore::new(active + queued)),
            capacity: active + queued,
        }
    }

    pub(crate) fn reserve(&self) -> CatalogResult<Reservation> {
        let total = self
            .total
            .clone()
            .try_acquire_owned()
            .map_err(|_| CatalogError::busy())?;
        Ok(Reservation {
            gate: self.clone(),
            total,
        })
    }

    pub(crate) async fn acquire(&self) -> CatalogResult<Permit> {
        self.reserve()?.wait().await
    }

    pub(crate) fn idle(&self) -> bool {
        self.total.available_permits() == self.capacity
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn 闸门有界且取消等待后归还名额() {
        let gate = Gate::new(1, 1);
        let first = gate.acquire().await.unwrap();
        assert!(!gate.idle());
        let second = {
            let gate = gate.clone();
            tokio::spawn(async move { gate.acquire().await })
        };
        while gate.total.available_permits() != 0 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            gate.acquire().await.err().unwrap().protocol().code,
            lxsc_proto::ErrorCode::Busy
        );
        second.abort();
        let _ = second.await;
        assert_eq!(gate.total.available_permits(), 1);
        drop(first);
        assert!(gate.idle());
    }
}
