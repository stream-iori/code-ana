use super::*;
#[derive(Clone)]
pub(super) struct MaintenanceService {
    store: Arc<dyn MaintenanceRepository>,
    runtime: Arc<task_runner::TaskService>,
}
impl MaintenanceService {
    pub(super) fn new(
        store: impl MaintenanceRepository + 'static,
        runtime: Arc<task_runner::TaskService>,
    ) -> Self {
        Self {
            runtime,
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
            MaintenanceCommand::Gc(mode) => Record::display(
                &self
                    .store
                    .gc_project(mode == MaintenanceMode::Apply, Some(project))?,
            )?,
            MaintenanceCommand::Recover(mode) => {
                ensure!(
                    active_tasks <= 1,
                    DomainError::new(ErrorCode::RecoveryRequiresDrain, "")
                );
                let apply = mode == MaintenanceMode::Apply;
                let mut result = self.store.recover(apply)?;
                if apply {
                    self.runtime.reconcile(true)?;
                    result.graph_issues = self.store.graph_issues();
                }
                Record::display(&result)?
            }
        };
        Ok(Output {
            records: vec![record],
            evidence: Evidence::complete(),
            ..Default::default()
        })
    }
}
