//! Composition for one operation. Services receive task-bound controls explicitly.
use super::{operation_router, paging, ports, reports, task_runner, worker_service};
use crate::indexing::IndexTask;
use crate::ports::IndexService;
use crate::ports::repositories::{ComparisonRepository, QueryRepository};
use anyhow::Result;
use codeana_config::Capture;
use codeana_model::{IndexCommand, ResourceLimits, TaskResult};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
#[derive(Clone)]
pub(super) struct TaskExecution {
    pub queries: Arc<dyn QueryRepository>,
    pub comparisons: Arc<dyn ComparisonRepository>,
    pub user_query_limits: ResourceLimits,
    pub index: IndexService<ports::storage::IndexAdapter>,
    pub index_worktree: Arc<dyn ports::IndexWorktree>,
    pub workers: Arc<worker_service::WorkerService>,
    pub paging: paging::PagingService,
    pub reports: reports::ReportService,
    pub operations: operation_router::OperationRouter,
}
impl TaskExecution {
    pub(super) async fn index(
        &self,
        task: task_runner::TaskContext,
        req: &IndexCommand,
        capture: Capture,
        cancel: &CancellationToken,
    ) -> Result<TaskResult> {
        IndexTask {
            index: self.index.clone(),
            worktree: self.index_worktree.clone(),
            task,
            workers: self.workers.clone(),
            reports: self.reports.clone(),
        }
        .index(req, capture, cancel)
        .await
    }
}
