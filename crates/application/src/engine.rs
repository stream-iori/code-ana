//! Compose services and expose daemon operations.
use super::{
    Event, ShutdownReason, TaskReplay, TaskWatch, doctor, foreground_query, index_refresh,
    maintenance, operation_router, paging, ports, presentation, query_batch, query_service,
    reports, scheduler, task_execution, task_runner, worker_diagnostics, worker_service,
};
use crate::ports::IndexService;
use anyhow::{Context, Result};
use codeana_model::{GraphIssue, QueryPlan, TaskInput, TaskResult};
use codeana_storage::Store;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub struct DirectQuery {
    pub result: TaskResult,
    pub bytes: Vec<u8>,
    pub(super) _lease: Option<(task_runner::Activity, scheduler::Admission)>,
}
pub struct Engine {
    index_refresh: Vec<codeana_config::IndexRefresh>,
    runtime: Arc<task_runner::TaskService>,
    execution: task_execution::TaskExecution,
    generation: String,
}
impl Engine {
    pub fn new(home: &Path, mock: Option<PathBuf>, generation: String) -> Result<Arc<Self>> {
        Self::with_worker_diagnostics(home, mock, generation, None)
    }
    pub fn with_worker_diagnostics(
        home: &Path,
        mock: Option<PathBuf>,
        generation: String,
        diagnostics: Option<worker_diagnostics::Incoming>,
    ) -> Result<Arc<Self>> {
        let user = codeana_config::load_user(home)?;
        let user_query_limits = codeana_config::user_query_limits(&user)?;
        let store = Store::open(home)?
            .with_query_readers(user.limits.max_query_tasks.unwrap_or(2))
            .with_blob_compression(
                user.storage.blob_compression == codeana_config::BlobCompression::Auto,
            );
        let index_refresh = user.daemon.index_refresh.clone();
        let runtime = task_runner::TaskService::new(store.clone(), &user)?;
        let mut worker_service = worker_service::WorkerService::new(home.to_path_buf(), mock, user);
        worker_service.diagnostics = diagnostics;
        let workers = Arc::new(worker_service);
        let paging = paging::PagingService::new(store.clone());
        let reports = reports::ReportService::new(store.clone());
        let maintenance = maintenance::MaintenanceService::new(store.clone(), runtime.reconciler());
        let doctor = doctor::DoctorService::new(generation.clone(), workers.clone());
        let query = query_service::QueryService::new(store.clone(), paging.clone());
        let operations = operation_router::OperationRouter::new(
            query,
            reports.clone(),
            doctor,
            maintenance.clone(),
        );
        let index = ports::storage::IndexAdapter(store.clone());
        let execution = task_execution::TaskExecution {
            queries: Arc::new(store.clone()),
            comparisons: Arc::new(store),
            user_query_limits,
            index: IndexService::new(index.clone()),
            index_worktree: Arc::new(index),
            workers,
            paging,
            reports,
            operations,
        };
        runtime.recover_unfinished()?;
        Ok(Arc::new(Self {
            index_refresh,
            runtime,
            execution,
            generation,
        }))
    }
    pub fn generation(&self) -> &str {
        &self.generation
    }
    pub fn graph_issues(&self) -> Vec<GraphIssue> {
        presentation::recovery::issues(self.runtime.graph_issues())
    }
    pub fn is_mock(&self) -> bool {
        self.execution.workers.is_mock()
    }
    pub fn java_available(&self) -> bool {
        self.execution.workers.java_available()
    }
    pub fn is_draining(&self) -> bool {
        self.runtime.is_draining()
    }
    pub fn drain(&self) {
        self.runtime.drain();
    }
    pub fn cancel_all(&self) {
        self.runtime.cancel_all(ShutdownReason::Stop);
    }
    pub fn stop_on_signal(&self) {
        self.runtime.cancel_all(ShutdownReason::Signal);
    }
    pub fn shutdown_reason(&self) -> Option<ShutdownReason> {
        self.runtime.shutdown_reason()
    }
    pub async fn close_resident_resources(&self) {
        self.runtime.close_query_readers();
        self.execution.workers.close_idle().await;
    }
    pub fn shutdown_token(&self) -> CancellationToken {
        self.runtime.shutdown_token()
    }
    pub async fn task(&self, id: &str) -> Result<ports::TaskSnapshot> {
        self.runtime.task(id).await
    }
    pub fn task_events(&self, id: &str, after: u64) -> Result<Vec<(u64, Event)>> {
        self.runtime.task_events(id, after)
    }
    pub fn watch_task(&self, id: &str) -> Option<TaskWatch> {
        self.runtime.watch_task(id)
    }
    pub fn pin_task_replay(&self, id: &str) -> Result<TaskReplay> {
        Ok(TaskReplay {
            lease: self.runtime.pin_task_replay(id)?,
        })
    }
    pub fn touch(&self) {
        self.runtime.touch();
    }
    pub fn active(&self) -> usize {
        self.runtime.active()
    }
    pub async fn submit(&self, req: TaskInput) -> Result<String> {
        // Once registered, a write belongs to the runtime even if SubmitTask disconnects.
        let trace = codeana_contracts::diagnostics::current();
        tokio::spawn(trace.scope(task_runner::TaskRunner::submit(
            self.runtime.clone(),
            self.execution.clone(),
            req,
            false,
        )))
        .await??
        .context("manual task must be accepted or return an error")
    }
    pub fn query_token(&self) -> CancellationToken {
        self.runtime.batch_token()
    }
    pub async fn query(&self, plan: QueryPlan, cancel: CancellationToken) -> Result<DirectQuery> {
        match plan {
            QueryPlan::Single(req) => {
                foreground_query::direct_query(&self.runtime, &self.execution, *req, cancel).await
            }
            QueryPlan::Batch(batch) => {
                query_batch::run(
                    self.runtime.clone(),
                    self.execution.queries.clone(),
                    *batch,
                    cancel,
                )
                .await
            }
        }
    }
    /// True only if the signal was sent to a live control handle.
    pub fn signal_cancel(&self, id: &str) -> bool {
        self.runtime.signal_cancel(id)
    }
    pub fn maintenance(self: &Arc<Self>) {
        self.runtime.maintenance();
        index_refresh::start(&self.index_refresh, &self.runtime, &self.execution);
    }
}
