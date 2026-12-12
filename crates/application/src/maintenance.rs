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
        req: &Request,
        project: &str,
        active_tasks: usize,
    ) -> Result<Output> {
        let record = match req.operation {
            Operation::Gc => Record::display(&self.store.gc_project(req.execute, Some(project))?)?,
            Operation::Recover => {
                ensure!(
                    active_tasks <= 1,
                    DomainError::new(ErrorCode::RecoveryRequiresDrain, "")
                );
                Record::display(&self.store.recover(req.execute)?)?
            }
            _ => bail!(DomainError::new(
                ErrorCode::UnsupportedOperation,
                req.operation.to_string()
            )),
        };
        Ok(Output {
            records: vec![record],
            evidence: Evidence::complete(),
            ..Default::default()
        })
    }
}
