use super::{presentation, task_runner};
use crate::ports::repositories::MaintenanceRepository;
use anyhow::{Result, ensure};
use codeana_model::{
    DomainError, ErrorCode, Evidence, MaintenanceCommand, MaintenanceMode, Output, Record,
};
use std::sync::Arc;
#[derive(Clone)]
pub(super) struct MaintenanceService {
    store: Arc<dyn MaintenanceRepository>,
    reconciler: task_runner::TaskReconciler,
}
impl MaintenanceService {
    pub(super) fn new(
        store: impl MaintenanceRepository + 'static,
        reconciler: task_runner::TaskReconciler,
    ) -> Self {
        Self {
            reconciler,
            store: Arc::new(store),
        }
    }
    pub(super) fn execute(
        &self,
        command: MaintenanceCommand,
        project: &str,
        active_tasks: usize,
    ) -> Result<Output> {
        let record = match command {
            MaintenanceCommand::Gc(mode) => {
                let result = self
                    .store
                    .gc_project(mode == MaintenanceMode::Apply, Some(project))?;
                Record::display(&presentation::recovery::gc(result))?
            }
            MaintenanceCommand::Recover(mode) => {
                ensure!(
                    active_tasks <= 1,
                    DomainError::new(ErrorCode::RecoveryRequiresDrain, "")
                );
                let apply = mode == MaintenanceMode::Apply;
                let mut result = self.store.recover(apply)?;
                if apply {
                    self.reconciler.reconcile_pending()?;
                    result.graph_issues = self.store.graph_issues();
                }
                Record::display(&presentation::recovery::recovery_result(result))?
            }
        };
        Ok(Output {
            records: vec![record],
            evidence: Evidence::complete(),
            ..Default::default()
        })
    }
}
