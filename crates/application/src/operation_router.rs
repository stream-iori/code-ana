//! Application use-case composition. Domain services keep their own policies.
use super::*;
#[derive(Clone)]
pub(super) struct OperationRouter {
    query: query_service::QueryService,
    store: Arc<dyn ProjectCatalog>,
    reports: reports::ReportService,
    doctor: doctor::DoctorService,
    maintenance: maintenance::MaintenanceService,
}
impl OperationRouter {
    pub(super) fn new(
        query: query_service::QueryService,
        store: impl ProjectCatalog + 'static,
        reports: reports::ReportService,
        doctor: doctor::DoctorService,
        maintenance: maintenance::MaintenanceService,
    ) -> Self {
        Self {
            query,
            store: Arc::new(store),
            reports,
            doctor,
            maintenance,
        }
    }
    pub(super) fn execute(
        &self,
        command: &BoundCommand,
        req: &Request,
        cancel: &CancellationToken,
        active_tasks: usize,
    ) -> Result<TaskResult> {
        ensure!(
            !cancel.is_cancelled(),
            DomainError::new(ErrorCode::Cancelled, "")
        );
        if let TaskCommand::Query(query) = command {
            return self.query.execute(query, req, cancel);
        }
        let (project, _) = self.store.project_path(&req.project)?;
        let output = match command {
            TaskCommand::Doctor => self.doctor.doctor(Path::new(&req.project), req)?,
            TaskCommand::Gc { .. } | TaskCommand::Recover => {
                self.maintenance.execute(req, &project, active_tasks)?
            }
            TaskCommand::Report => self.reports.report(req, &project)?,
            _ => bail!(DomainError::new(
                ErrorCode::UnsupportedOperation,
                req.operation.to_string()
            )),
        };
        Ok(TaskResult::success(output))
    }
}
