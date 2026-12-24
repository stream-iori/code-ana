//! Domain commands separate transport parameters from the query and index policies.
use crate::{
    AnalysisWorld, BuildOverrides, Direction, DispatchAlgorithm, DomainError, ErrorCode,
    Instantiability, Operation, RevisionId, SearchIn, SourceMode, Stage, TaskInput, compare,
};
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OperationArgs {
    pub verify_inventory: bool,
    pub verify_content: bool,
    pub before: Option<u32>,
    pub after: Option<u32>,
    pub owner: bool,
    pub source_mode: Option<SourceMode>,
    pub operation: Operation,
    pub selector: String,
    pub scope: String,
    pub world: String,
    pub module: String,
    pub direction: Direction,
    pub relation: String,
    pub unique: bool,
    pub meta: bool,
    pub instantiability: Instantiability,
    pub transitive: bool,
    pub algorithm: DispatchAlgorithm,
    pub analysis_world: AnalysisWorld,
    pub target: String,
    pub name: String,
    pub stages: Vec<Stage>,
    pub max_records: u32,
    pub max_output_bytes: u64,
    pub depth: u32,
    pub signature: String,
    pub package: String,
    pub package_prefix: String,
    pub paths: Vec<String>,
    pub entity_kind: String,
    pub annotation: String,
    pub visibility: String,
    pub synthetic: Option<bool>,
    pub text_regex: bool,
    pub text_ignore_case: bool,
    pub text_context: u32,
    pub search_in: SearchIn,
    pub overview_section: String,
    pub overview_depth: u32,
}
impl From<&TaskInput> for OperationArgs {
    fn from(value: &TaskInput) -> Self {
        value.command.clone()
    }
}
impl From<&OperationArgs> for OperationArgs {
    fn from(value: &OperationArgs) -> Self {
        value.clone()
    }
}
#[derive(Debug, Clone)]
pub struct IndexCommand {
    pub repair_blobs: bool,
    pub full: bool,
    pub resume: bool,
    pub strict: bool,
    pub expected_revision: RevisionId,
}
impl From<&TaskInput> for IndexCommand {
    fn from(r: &TaskInput) -> Self {
        Self {
            repair_blobs: r.full && !r.activate && !r.resume,
            full: r.full || r.activate,
            resume: r.resume,
            strict: r.strict,
            expected_revision: r.expected_revision.clone().into(),
        }
    }
}
#[derive(Debug, Clone)]
pub struct ReportCommand {
    pub target: String,
    pub base: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaintenanceMode {
    Preview,
    Apply,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaintenanceCommand {
    Gc(MaintenanceMode),
    Recover(MaintenanceMode),
}

#[derive(Debug, Clone)]
pub enum TaskCommand<Q = Box<OperationArgs>> {
    Index(IndexCommand),
    Compare(Box<compare::Command>),
    Query(Q),
    Doctor(BuildOverrides),
    Report(ReportCommand),
    Maintenance(MaintenanceCommand),
}
impl TryFrom<&TaskInput> for TaskCommand {
    type Error = DomainError;
    fn try_from(r: &TaskInput) -> Result<Self, Self::Error> {
        Self::bind(r, |request| Ok(Box::new(request.into())))
    }
}
impl<Q> TaskCommand<Q> {
    pub fn bind<E: From<DomainError>>(
        r: &TaskInput,
        query: impl FnOnce(&TaskInput) -> Result<Q, E>,
    ) -> Result<Self, E> {
        use Operation::*;
        let mode = if r.execute {
            MaintenanceMode::Apply
        } else {
            MaintenanceMode::Preview
        };
        Ok(match r.command.operation {
            Index => Self::Index(r.into()),
            Compare => Self::Compare(Box::new(r.try_into()?)),
            Doctor => Self::Doctor(r.overrides.clone()),
            Report => Self::Report(ReportCommand {
                target: r.command.selector.clone(),
                base: (!r.base.is_empty()).then(|| r.base.clone()),
            }),
            Gc => Self::Maintenance(MaintenanceCommand::Gc(mode)),
            Recover => Self::Maintenance(MaintenanceCommand::Recover(mode)),
            Unspecified => return Err(DomainError::new(ErrorCode::UnsupportedOperation, "").into()),
            _ => Self::Query(query(r)?),
        })
    }
    pub fn requires_analysis(&self) -> bool {
        matches!(self, Self::Index(_))
    }
    pub fn requires_writer(&self) -> bool {
        matches!(
            self,
            Self::Index(_)
                | Self::Maintenance(
                    MaintenanceCommand::Recover(_) | MaintenanceCommand::Gc(MaintenanceMode::Apply)
                )
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stability_only_explicit_full_build_repairs() {
        for (full, activate, resume, repair) in [
            (true, false, false, true),
            (false, false, false, false),
            (false, true, false, false),
            (true, true, false, false),
            (true, false, true, false),
            (false, false, true, false),
        ] {
            let command = IndexCommand::from(&TaskInput {
                full,
                activate,
                resume,
                ..Default::default()
            });
            assert_eq!(command.repair_blobs, repair);
        }
    }
}
