//! Composition for one operation. Services receive task-bound controls explicitly.
use super::*;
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
        let cancel = cancel.child_token();
        let mut workers = self.workers.scoped();
        workers.track(&cancel, Some(task.control.publication.clone()));
        let workers = Arc::new(workers);
        let result = IndexTask {
            index: self
                .index
                .clone()
                .with_blob_repair(req.repair_blobs.then(|| capture.project.clone())),
            worktree: self.index_worktree.clone(),
            task,
            workers: workers.clone(),
            reports: self.reports.clone(),
        }
        .index(req, capture, &cancel)
        .await;
        let budget = workers.check_budget();
        if !matches!(&result, Ok(done) if done.publication==PublicationState::Published) {
            budget?;
        }
        result
    }
}
