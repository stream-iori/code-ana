use super::*;
#[derive(Clone)]
pub(super) struct MaintenanceService {
    store: Arc<dyn MaintenanceRepository>,
}
impl MaintenanceService {
    pub(super) fn new(store: impl MaintenanceRepository + 'static) -> Self {
        Self {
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
                Record::display(&self.store.recover(mode == MaintenanceMode::Apply)?)?
            }
        };
        Ok(Output {
            records: vec![record],
            evidence: Evidence::complete(),
            ..Default::default()
        })
    }
}
