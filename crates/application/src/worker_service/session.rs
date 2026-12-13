//! Per-operation worker resources. A session cannot be cloned or outlive the pool.
use super::*;

pub(crate) enum SessionMode {
    Index(Arc<PublicationFence>),
    Historical,
}

pub(crate) struct WorkerSession<'a> {
    pub(super) service: &'a WorkerService,
    pub(super) cancel: CancellationToken,
    pub(super) deadline: Option<Instant>,
    pub(super) budget: Option<Arc<worker_budget::Budget>>,
    pub(super) reuse_java: bool,
    remaining: OwnedSemaphorePermit,
}

impl WorkerService {
    pub(crate) async fn session(
        &self,
        mode: SessionMode,
        count: usize,
        cancel: &CancellationToken,
        deadline: Option<Instant>,
    ) -> Result<WorkerSession<'_>> {
        let reserve = self
            .capacity
            .reserve(count, cancel, || drop(self.take_java()));
        let remaining = match deadline {
            Some(end) => tokio::time::timeout_at(end.into(), reserve)
                .await
                .map_err(|_| {
                    DomainError::new(ErrorCode::Timeout, "waiting for worker processes")
                })??,
            None => reserve.await?,
        };
        let (publication, reuse_java) = match mode {
            SessionMode::Index(fence) => (Some(fence), self.can_keep_java()),
            SessionMode::Historical => (None, false),
        };
        let budget = self
            .user
            .limits
            .max_task_rss_bytes
            .map(|limit| self.sampler.track(limit, cancel.clone(), publication));
        Ok(WorkerSession {
            service: self,
            cancel: cancel.clone(),
            deadline,
            budget,
            reuse_java,
            remaining,
        })
    }
}

impl WorkerSession<'_> {
    pub(crate) fn token(&self) -> CancellationToken {
        self.cancel.clone()
    }

    pub(super) fn slot(&mut self) -> Result<OwnedSemaphorePermit> {
        self.remaining
            .split(1)
            .context("worker reservation exhausted")
    }

    pub(crate) fn check_budget(&self) -> Result<()> {
        self.budget.as_ref().map_or(Ok(()), |budget| budget.check())
    }
}
