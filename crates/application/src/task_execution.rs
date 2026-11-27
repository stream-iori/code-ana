//! Composition for one operation. Services receive task-bound controls explicitly.
use super::*;
#[derive(Clone)]
pub(super) struct TaskExecution {
    pub index: IndexService<ports::storage::IndexAdapter>,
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
            task,
            workers: self.workers.clone(),
            reports: self.reports.clone(),
        }
        .index(req, capture, cancel)
        .await
    }
}
