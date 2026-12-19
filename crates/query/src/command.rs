//! Convert the flat command/cursor format to arguments consumed by each executor.
use super::{Filters, OperationArgs, input_contract, pipeline, preflight_query, text_matcher};
use anyhow::{Result, bail, ensure};
use codeana_model::{
    AnalysisWorld, Direction, DispatchAlgorithm, DomainError, Endpoint, ErrorCode, Instantiability,
    Operation, QueryPageLimits, SearchIn, SourceMode, VisibilityFilter,
};

#[derive(Default, Clone)]
pub(super) struct Selection {
    pub selector: String,
    pub scope: String,
    pub world: String,
    pub module: String,
    pub unique: bool,
    pub name: String,
    pub signature: String,
    pub package: String,
    pub package_prefix: String,
    pub paths: Option<std::sync::Arc<globset::GlobSet>>,
    pub entity_kind: String,
    pub annotation: String,
    pub visibility: Option<VisibilityFilter>,
    pub synthetic: Option<bool>,
}

#[derive(Clone, Copy)]
pub(super) struct Traversal {
    pub direction: Direction,
    pub depth: u32,
}

pub(super) enum Occurrence {
    References {
        direction: Direction,
        relation: String,
    },
    CallSites(Direction),
    Annotations {
        meta: bool,
    },
}

pub(super) struct Hierarchy {
    pub type_relations: bool,
    pub relation: String,
    pub direction: Direction,
    pub transitive: bool,
    pub depth: u32,
}

pub(super) struct DispatchOptions {
    pub algorithm: DispatchAlgorithm,
    pub analysis_world: AnalysisWorld,
    pub depth: u32,
}

pub(super) struct RuntimeOptions {
    pub instantiability: Instantiability,
    pub analysis_world: AnalysisWorld,
    pub depth: u32,
}

pub(super) struct OverviewOptions {
    pub section: String,
    pub depth: u32,
    pub relation: String,
    pub direction: Direction,
}

pub(super) struct TextPattern {
    pub matcher: Option<regex::Regex>,
    pub context: u32,
}

#[derive(Clone, Copy)]
pub(super) struct SourceOptions {
    pub mode: SourceMode,
    pub page: QueryPageLimits,
}

pub(super) enum QueryExecution {
    SearchCode(SearchIn),
    SearchComments,
    SearchText(TextPattern),
    Graph(GraphOperation),
}

pub(super) enum GraphOperation {
    Resolve,
    Structure(u32),
    Source,
    Overview(OverviewOptions),
    Occurrences(Occurrence),
    Calls(Traversal),
    Trace {
        traversal: Traversal,
        target: String,
    },
    Relations(Hierarchy),
    Runtime(RuntimeOptions),
    Dispatch(DispatchOptions),
    Pipeline(Vec<CompiledStage>),
}

pub(super) struct CompiledStage {
    pub operation: Operation,
    pub endpoint: Endpoint,
    pub query: CompiledQuery,
}

pub struct CompiledQuery {
    pub(super) selection: Selection,
    pub(super) source: SourceOptions,
    pub(super) all_coverage: bool,
    pub(super) action: QueryExecution,
}

#[cfg(test)]
thread_local! { pub(super) static COMPILES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

impl CompiledQuery {
    pub fn is_name_search(&self) -> bool {
        matches!(self.action, QueryExecution::SearchCode(SearchIn::Names))
    }
    pub fn source_mode(&self) -> SourceMode {
        self.source.mode
    }
    pub fn output_source_mode(&self) -> Option<SourceMode> {
        match &self.action {
            QueryExecution::Graph(GraphOperation::Source) => Some(self.source.mode),
            QueryExecution::Graph(GraphOperation::Pipeline(stages)) => {
                stages.last()?.query.output_source_mode()
            }
            _ => None,
        }
    }
    pub fn text(&self) -> Option<&Self> {
        match &self.action {
            QueryExecution::SearchText(_) => Some(self),
            QueryExecution::Graph(GraphOperation::Pipeline(stages)) if stages.len() == 1 => {
                stages[0].query.text()
            }
            _ => None,
        }
    }
    pub fn literal_pattern(&self) -> Option<&str> {
        match &self.action {
            QueryExecution::SearchText(TextPattern { matcher: None, .. }) => {
                Some(&self.selection.selector)
            }
            _ => None,
        }
    }
    pub fn compile(req: OperationArgs) -> Result<Self> {
        Self::compile_with(req, None)
    }
    pub(super) fn compile_with(mut req: OperationArgs, common: Option<&Filters>) -> Result<Self> {
        #[cfg(test)]
        COMPILES.with(|n| n.set(n.get() + 1));
        let filters = preflight_query(&req, common)?;
        let page = QueryPageLimits::from(&req);
        let traversal = Traversal {
            direction: req.direction,
            depth: req.depth,
        };
        let all_coverage = req.operation == Operation::RuntimeImplementations
            || req.direction == Direction::Incoming
                && matches!(
                    req.operation,
                    Operation::Calls
                        | Operation::CallSites
                        | Operation::References
                        | Operation::TypeRelations
                        | Operation::CallableRelations
                        | Operation::Trace
                );
        let graph = |op| QueryExecution::Graph(op);
        let action = match req.operation {
            Operation::Resolve => graph(GraphOperation::Resolve),
            Operation::Structure => graph(GraphOperation::Structure(req.depth)),
            Operation::SearchCode => QueryExecution::SearchCode(req.search_in),
            Operation::SearchComments => QueryExecution::SearchComments,
            Operation::SearchText => QueryExecution::SearchText(TextPattern {
                matcher: text_matcher(&req)?,
                context: req.text_context,
            }),
            Operation::Source => graph(GraphOperation::Source),
            Operation::Overview => graph(GraphOperation::Overview(OverviewOptions {
                section: req.overview_section,
                depth: req.overview_depth,
                relation: req.relation,
                direction: req.direction,
            })),
            Operation::Calls => graph(GraphOperation::Calls(traversal)),
            Operation::Trace => {
                ensure!(
                    !req.target.is_empty(),
                    DomainError::new(ErrorCode::TraceTargetRequired, "")
                );
                graph(GraphOperation::Trace {
                    traversal,
                    target: req.target,
                })
            }
            Operation::CallSites => graph(GraphOperation::Occurrences(Occurrence::CallSites(
                req.direction,
            ))),
            Operation::References => graph(GraphOperation::Occurrences(Occurrence::References {
                direction: req.direction,
                relation: req.relation,
            })),
            Operation::Annotations => graph(GraphOperation::Occurrences(Occurrence::Annotations {
                meta: req.meta,
            })),
            Operation::TypeRelations | Operation::CallableRelations => {
                let type_relations = req.operation == Operation::TypeRelations;
                let relations = input_contract::hierarchy_relations(req.operation);
                let valid = req.relation.is_empty() || relations.contains(&req.relation.as_str());
                ensure!(
                    valid,
                    DomainError::new(
                        ErrorCode::HierarchyRelationInvalid,
                        format!("--relation expects {}", relations.join(", "))
                    )
                );
                graph(GraphOperation::Relations(Hierarchy {
                    type_relations,
                    relation: req.relation,
                    direction: req.direction,
                    depth: req.depth,
                    transitive: req.transitive,
                }))
            }
            Operation::RuntimeImplementations => {
                ensure!(
                    req.relation.is_empty(),
                    DomainError::new(ErrorCode::RuntimeRelationNotSupported, "")
                );
                graph(GraphOperation::Runtime(RuntimeOptions {
                    instantiability: req.instantiability,
                    analysis_world: req.analysis_world,
                    depth: req.depth,
                }))
            }
            Operation::Dispatch => graph(GraphOperation::Dispatch(DispatchOptions {
                algorithm: req.algorithm,
                analysis_world: req.analysis_world,
                depth: req.depth,
            })),
            Operation::Pipeline => graph(GraphOperation::Pipeline(pipeline::compile(
                &mut req, &filters,
            )?)),
            op => bail!(DomainError::new(
                ErrorCode::UnsupportedOperation,
                op.to_string()
            )),
        };
        Ok(Self {
            source: SourceOptions {
                mode: req.source_mode.unwrap_or_default(),
                page,
            },
            all_coverage,
            action,
            selection: Selection {
                selector: req.selector,
                scope: req.scope,
                world: req.world,
                module: req.module,
                unique: req.unique,
                name: req.name,
                signature: req.signature,
                package: req.package,
                package_prefix: req.package_prefix,
                paths: filters.paths,
                entity_kind: req.entity_kind,
                annotation: req.annotation,
                visibility: filters.visibility,
                synthetic: req.synthetic,
            },
        })
    }
}
