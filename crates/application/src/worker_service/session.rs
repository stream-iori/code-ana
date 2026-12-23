//! Per-operation worker resources. A session cannot be cloned or outlive the pool.
use super::{WorkerService, worker_budget};
use anyhow::{Context, Result};
use codeana_model::{DomainError, ErrorCode, PublicationFence, PublicationState, TaskResult};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::OwnedSemaphorePermit;
use tokio_util::sync::CancellationToken;

enum SessionMode {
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
    pub(crate) async fn run_index(
        &self,
        ready: &crate::index_plan::ReadyUnits<'_>,
        control: &crate::task_runner::TaskControl,
        cancel: &CancellationToken,
        work: impl AsyncFnOnce(&mut WorkerSession<'_>) -> Result<TaskResult>,
    ) -> Result<TaskResult> {
        let count = if self.is_mock() { 1 } else { ready.units.len() };
        let mut session = self
            .session(
                SessionMode::Index(control.publication.clone()),
                count,
                cancel,
                control.deadline,
            )
            .await?;
        let result = work(&mut session).await;
        // A late sample cannot revoke an already durable commit.
        let budget = session.check_budget();
        if !matches!(&result, Ok(done) if done.publication == PublicationState::Published) {
            budget?;
        }
        result
    }

    pub(crate) async fn run_historical<T>(
        &self,
        cancel: &CancellationToken,
        deadline: Instant,
        work: impl AsyncFnOnce(&mut WorkerSession<'_>) -> Result<T>,
    ) -> Result<T> {
        let mut session = self
            .session(SessionMode::Historical, 1, cancel, Some(deadline))
            .await?;
        let result = work(&mut session).await;
        session.check_budget().and(result)
    }

    async fn session(
        &self,
        mode: SessionMode,
        count: usize,
        cancel: &CancellationToken,
        deadline: Option<Instant>,
    ) -> Result<WorkerSession<'_>> {
        let cancel = cancel.child_token();
        let reserve = self
            .capacity
            .reserve(count, &cancel, || drop(self.take_java()));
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
            cancel,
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

    pub(crate) fn declaration_budget(&self) -> Option<Arc<worker_budget::Budget>> {
        self.budget.clone()
    }

    pub(crate) fn slot(&mut self) -> Result<OwnedSemaphorePermit> {
        self.remaining
            .split(1)
            .context("worker reservation exhausted")
    }

    fn check_budget(&self) -> Result<()> {
        self.budget.as_ref().map_or(Ok(()), |budget| budget.check())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::Duration;

    #[tokio::test]
    async fn historical_sessions_share_capacity_but_not_cancellation_or_reuse() -> Result<()> {
        let mut user = codeana_config::UserConfig::default();
        user.limits.max_worker_processes = Some(1);
        let service = WorkerService::new(PathBuf::new(), None, user);
        let parent = CancellationToken::new();
        let index = service
            .session(SessionMode::Index(Arc::default()), 1, &parent, None)
            .await?;
        assert!(index.reuse_java);
        let err = service
            .run_historical(&parent, Instant::now(), async |_| Ok(()))
            .await
            .unwrap_err();
        assert_eq!(codeana_contracts::diagnostics::error_code(&err), "TIMEOUT");
        drop(index);
        service
            .run_historical(
                &parent,
                Instant::now() + Duration::from_secs(1),
                async |session| {
                    assert!(session.budget.is_none());
                    assert!(!session.reuse_java);
                    let _slot = session.slot()?;
                    assert!(session.slot().is_err());
                    session.token().cancel();
                    Ok(())
                },
            )
            .await?;
        assert!(!parent.is_cancelled());
        Ok(())
    }
}
