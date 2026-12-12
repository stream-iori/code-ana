//! Domain commands separate transport parameters from the query and index policies.
use crate::*;
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct QueryRequest {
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
impl From<&Request> for QueryRequest {
    fn from(value: &Request) -> Self {
        Self {
            source_mode: value.source_mode,
            operation: value.operation,
            selector: value.selector.clone(),
            scope: value.scope.clone(),
            world: value.world.clone(),
            module: value.module.clone(),
            direction: value.direction,
            relation: value.relation.clone(),
            unique: value.unique,
            meta: value.meta,
            instantiability: value.instantiability,
            transitive: value.transitive,
            algorithm: value.algorithm,
            analysis_world: value.analysis_world,
            target: value.target.clone(),
            name: value.name.clone(),
            stages: value.stages.clone(),
            max_records: value.max_records,
            max_output_bytes: value.max_output_bytes,
            depth: value.depth,
            signature: value.signature.clone(),
            package: value.package.clone(),
            package_prefix: value.package_prefix.clone(),
            paths: value.paths.clone(),
            entity_kind: value.entity_kind.clone(),
            annotation: value.annotation.clone(),
            visibility: value.visibility.clone(),
            synthetic: value.synthetic,
            text_regex: value.text_regex,
            text_ignore_case: value.text_ignore_case,
            text_context: value.text_context,
            search_in: value.search_in,
            overview_section: value.overview_section.clone(),
            overview_depth: value.overview_depth,
        }
    }
}

impl From<&QueryRequest> for QueryRequest {
    fn from(value: &QueryRequest) -> Self {
        value.clone()
    }
}
#[derive(Debug, Clone)]
pub struct IndexCommand {
    pub full: bool,
    pub resume: bool,
    pub strict: bool,
    pub expected_revision: RevisionId,
}
impl From<&Request> for IndexCommand {
    fn from(r: &Request) -> Self {
        Self {
            full: r.full || r.activate,
            resume: r.resume,
            strict: r.strict,
            expected_revision: r.expected_revision.clone().into(),
        }
    }
}
#[derive(Debug, Clone)]
pub enum TaskCommand<Q = Box<QueryRequest>> {
    Index(IndexCommand),
    Compare(Box<compare::Command>),
    Query(Q),
    Doctor,
    Report,
    Gc { execute: bool },
    Recover,
}
impl TryFrom<&Request> for TaskCommand {
    type Error = DomainError;
    fn try_from(r: &Request) -> Result<Self, Self::Error> {
        Self::bind(r, |request| Ok(Box::new(request.into())))
    }
}
impl<Q> TaskCommand<Q> {
    pub fn bind<E: From<DomainError>>(
        r: &Request,
        query: impl FnOnce(&Request) -> Result<Q, E>,
    ) -> Result<Self, E> {
        use Operation::*;
        Ok(match r.operation {
            Index => Self::Index(r.into()),
            Compare => Self::Compare(Box::new(r.try_into()?)),
            Doctor => Self::Doctor,
            Report => Self::Report,
            Gc => Self::Gc { execute: r.execute },
            Recover => Self::Recover,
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
            Self::Index(_) | Self::Recover | Self::Gc { execute: true }
        )
    }
}
