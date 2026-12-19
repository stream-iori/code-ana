//! One FIFO admission queue per daemon. Reservations travel with the child until reaped.
use anyhow::{Result, bail};
use codeana_model::{DomainError, ErrorCode};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

pub(super) struct WorkerCapacity {
    slots: Arc<Semaphore>,
    waiting: AtomicUsize,
    limit: usize,
}

impl WorkerCapacity {
    pub fn new(limit: Option<usize>) -> Self {
        let limit = limit.unwrap_or(16);
        Self {
            slots: Arc::new(Semaphore::new(limit)),
            waiting: AtomicUsize::new(0),
            limit,
        }
    }

    pub fn has_waiters(&self) -> bool {
        self.waiting.load(Ordering::SeqCst) > 0
    }

    // Tokio queues acquire_many in FIFO order. A waiter never holds a partial
    // set of running units while waiting for the remainder of its reservation.
    pub async fn reserve(
        &self,
        count: usize,
        cancel: &CancellationToken,
        evict_idle: impl FnOnce(),
    ) -> Result<OwnedSemaphorePermit> {
        use codeana_contracts::diagnostics::{self, Clock};
        let limit = self.limit;
        let clock = Clock::start();
        if count > limit {
            diagnostics::current().event(
                "worker_process_limit",
                Some("admission"),
                clock,
                serde_json::json!({"requested":count,"limit":limit}),
            );
            bail!(DomainError::new(
                ErrorCode::WorkerProcessLimit,
                format!("requested={count} limit={limit}")
            ));
        }
        struct Wait<'a>(&'a AtomicUsize);
        impl Drop for Wait<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        self.waiting.fetch_add(1, Ordering::SeqCst);
        let _waiting = Wait(&self.waiting);
        if self.slots.available_permits() < count || self.waiting.load(Ordering::SeqCst) > 1 {
            evict_idle();
        }
        let permits = tokio::select! {
            biased;
            _=cancel.cancelled()=>bail!(DomainError::new(ErrorCode::Cancelled,"waiting for worker processes")),
            result=self.slots.clone().acquire_many_owned(count as u32)=>result?,
        };
        diagnostics::current().event(
            "worker_reservation",
            Some("admission"),
            clock,
            serde_json::json!({"requested":count,"limit":limit,"available":self.slots.available_permits()}),
        );
        Ok(permits)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    #[tokio::test]
    async fn stability_zero_units_and_cancelled_wait_do_not_leak_slots() -> Result<()> {
        let service = WorkerCapacity::new(None);
        let cancel = CancellationToken::new();
        let all = service.reserve(16, &cancel, || unreachable!()).await?;
        let mut empty = service.reserve(0, &cancel, || unreachable!()).await?;
        assert!(empty.split(1).is_none());
        let stopped = cancel.child_token();
        stopped.cancel();
        let err = service.reserve(1, &stopped, || {}).await.unwrap_err();
        assert_eq!(
            codeana_contracts::diagnostics::error_code(&err),
            "CANCELLED"
        );
        drop(all);
        assert_eq!(service.slots.available_permits(), 16);
        Ok(())
    }

    #[tokio::test]
    async fn process_reservations_are_atomic_fifo_and_cancelable() -> Result<()> {
        let service = WorkerCapacity::new(Some(3));
        let cancel = CancellationToken::new();
        assert!(
            service
                .reserve(4, &cancel, || unreachable!())
                .await
                .unwrap_err()
                .to_string()
                .contains("WORKER_PROCESS_LIMIT")
        );
        let mut first = service.reserve(2, &cancel, || unreachable!()).await?;
        let slot = first.split(1).unwrap();
        let stopped = cancel.child_token();
        let future = service.reserve(2, &stopped, || {});
        tokio::pin!(future);
        assert!(
            tokio::time::timeout(Duration::from_millis(10), &mut future)
                .await
                .is_err()
        );
        let next = service.reserve(1, &cancel, || {});
        tokio::pin!(next);
        assert!(
            tokio::time::timeout(Duration::from_millis(10), &mut next)
                .await
                .is_err()
        );
        stopped.cancel();
        assert!(future.await.is_err());
        let _last = next.await?;
        assert!(!service.has_waiters());
        assert_eq!(service.slots.available_permits(), 0);
        drop(first);
        assert_eq!(service.slots.available_permits(), 1);
        drop(slot);
        assert_eq!(service.slots.available_permits(), 2);
        Ok(())
    }
}
