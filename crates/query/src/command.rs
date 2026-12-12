//! Convert the flat command/cursor format to arguments consumed by each executor.
use super::*;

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
    pub paths: Vec<String>,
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

pub(super) struct CompiledQuery {
    pub selection: Selection,
    pub source: SourceOptions,
    pub all_coverage: bool,
    pub action: QueryExecution,
}

impl CompiledQuery {
    pub fn compile(req: Request) -> Result<Self> {
        let visibility = preflight_query(&req)?;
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
                let valid = if type_relations {
                    matches!(
                        req.relation.as_str(),
                        "" | "extends" | "implements" | "wires_possible"
                    )
                } else {
                    matches!(
                        req.relation.as_str(),
                        "" | "overrides" | "implements_method"
                    )
                };
                ensure!(
                    valid,
                    DomainError::new(ErrorCode::HierarchyRelationInvalid, "")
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
            Operation::Pipeline => graph(GraphOperation::Pipeline(pipeline::compile(&req)?)),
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
                paths: req.paths,
                entity_kind: req.entity_kind,
                annotation: req.annotation,
                visibility,
                synthetic: req.synthetic,
            },
        })
    }
}
