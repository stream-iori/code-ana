use super::*;
#[derive(Clone)]
pub(super) struct MaintenanceService {
    store: Store,
}
impl MaintenanceService {
    pub(super) fn new(store: Store) -> Self {
        Self { store }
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
    pub(super) async fn after_publish(&self, project: String) -> Result<Result<()>> {
        let store = self.store.clone();
        let trace = codeana_contracts::diagnostics::current();
        Ok(tokio::task::spawn_blocking(move || {
            trace.sync(|| store.gc_project(true, Some(&project)).map(|_| ()))
        })
        .await?)
    }
}
