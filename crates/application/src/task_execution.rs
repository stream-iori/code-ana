//! Composition for one operation. Services receive task-bound controls explicitly.
use super::*;
#[derive(Clone)]
pub(super) struct TaskExecution {
    pub index: IndexService<ports::storage::IndexAdapter>,
    pub workers: Arc<worker_service::WorkerService>,
    pub history: history::HistoryService,
    pub reports: reports::ReportService,
    pub operations: operation_router::OperationRouter,
}
impl TaskExecution {
    pub(super) async fn index(
        &self,
        task: task_runner::TaskContext,
        req: &IndexCommand,
        capture: Capture,
        snapshot: Option<history::Snapshot>,
        cancel: &CancellationToken,
    ) -> Result<TaskResult> {
        IndexTask {
            snapshot,
            index: self.index.clone(),
            task,
            workers: self.workers.clone(),
            reports: self.reports.clone(),
        }
        .index(req, capture, cancel)
        .await
    }
    pub(super) async fn snapshot(
        &self,
        task: task_runner::TaskContext,
        req: &Request,
        capture: Option<Capture>,
        cancel: &CancellationToken,
    ) -> Result<TaskResult> {
        let deadline = task
            .control
            .deadline
            .expect("accepted snapshot has a deadline");
        self.history
            .snapshot(
                req,
                capture,
                cancel,
                deadline,
                |capture, snapshot| async move {
                    self.index(
                        task,
                        &IndexCommand::from(req),
                        capture,
                        Some(snapshot),
                        cancel,
                    )
                    .await
                },
            )
            .await
    }
}
