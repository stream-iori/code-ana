//! Application use-case composition. Domain services keep their own policies.
use super::{BoundCommand, doctor, maintenance, query_service, reports};
use anyhow::{Result, bail, ensure};
use codeana_model::{DomainError, ErrorCode, TaskCommand, TaskInput, TaskResult};
use std::path::Path;
use tokio_util::sync::CancellationToken;
#[derive(Clone)]
pub(super) struct OperationRouter {
    query: query_service::QueryService,
    reports: reports::ReportService,
    doctor: doctor::DoctorService,
    maintenance: maintenance::MaintenanceService,
}
impl OperationRouter {
    pub(super) fn new(
        query: query_service::QueryService,
        reports: reports::ReportService,
        doctor: doctor::DoctorService,
        maintenance: maintenance::MaintenanceService,
    ) -> Self {
        Self {
            query,
            reports,
            doctor,
            maintenance,
        }
    }
    pub(super) fn execute(
        &self,
        command: &BoundCommand,
        project: &str,
        req: &TaskInput,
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
        let output = match command {
            TaskCommand::Doctor(overrides) => {
                self.doctor.doctor(Path::new(&req.project), overrides)?
            }
            TaskCommand::Maintenance(action) => {
                self.maintenance.execute(*action, project, active_tasks)?
            }
            TaskCommand::Report(report) => self.reports.report(report, project)?,
            _ => bail!(DomainError::new(
                ErrorCode::UnsupportedOperation,
                req.command.operation.to_string()
            )),
        };
        Ok(TaskResult::success(output))
    }
}
