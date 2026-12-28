//! Bounded typed stage execution; no JSON field lookup or record cloning between stages.
use super::{
    CompiledQuery, CompiledStage, Filters, OperationArgs, dispatch, hierarchy_options,
    input_contract, reference_relations, resource_output, source,
};
use anyhow::Context;
use anyhow::{Result, bail, ensure};
use codeana_model::SourceLink;
use codeana_model::{
    Direction, DomainError, Endpoint, ErrorCode, Evidence, GraphReader, Operation, QueryAction,
    Record, RecordEndpoints, SearchIn, Stage, StageEvidence,
};
use std::collections::BTreeMap;
use std::fmt;

/// Zero-based stage index, mapped to a physical line by the CLI.
#[derive(Debug)]
pub struct PipelineStageIndex(pub usize);

impl fmt::Display for PipelineStageIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "pipeline stage {}", self.0 + 1)
    }
}

pub(super) fn preflight(request: &OperationArgs) -> Result<()> {
    ensure!(
        !request.stages.is_empty(),
        DomainError::new(ErrorCode::PipelineRequired, "at least one stage")
    );
    let mut input = None;
    for (index, stage) in request.stages.iter().enumerate() {
        input =
            Some(validate_stage(stage, input, request).with_context(|| PipelineStageIndex(index))?);
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct StageOutput {
    endpoints: RecordEndpoints,
    entity_only: bool,
    explicit: bool,
}

/// The CLI and endpoint errors describe the same transitions the compiler accepts.
pub fn stage_handoff(operation: Operation) -> Option<String> {
    Some(StageOutput::for_operation(operation).ok()?.handoff())
}

impl StageOutput {
    fn handoff(self) -> String {
        if matches!(self.endpoints, RecordEndpoints::None) {
            return "Terminal stage. No navigable endpoints.".into();
        }
        let mut text = if self.explicit {
            "Next stage requires --from".to_owned()
        } else {
            "Next stage can consume this result directly. Omit --from".to_owned()
        };
        if !self.entity_only {
            let names = [
                Endpoint::Caller,
                Endpoint::Callee,
                Endpoint::Parent,
                Endpoint::Target,
                Endpoint::Site,
            ]
            .into_iter()
            .filter(|e| self.endpoints.supports(*e))
            .map(|e| e.as_str())
            .collect::<Vec<_>>();
            if !self.explicit {
                text.push_str(" or choose");
            }
            text.push(' ');
            text.push_str(&names.join("|"));
        }
        text
    }

    fn for_operation(operation: Operation) -> Result<Self> {
        use Operation::*;
        let (endpoints, entity_only, explicit) = match operation {
            Source | SearchText | Overview => (RecordEndpoints::None, false, false),
            Calls => (RecordEndpoints::Call, false, true),
            Trace => (RecordEndpoints::Trace, false, true),
            Dispatch => (RecordEndpoints::Dispatch, false, true),
            TypeRelations | CallableRelations => (RecordEndpoints::Fact, false, true),
            CallSites | References => (RecordEndpoints::Fact, false, false),
            SearchComments => (RecordEndpoints::Comment, true, false),
            Resolve | SearchCode | Structure | Annotations | RuntimeImplementations => {
                (RecordEndpoints::Fact, true, false)
            }
            _ => bail!(DomainError::new(
                ErrorCode::UnsupportedStage,
                operation.to_string()
            )),
        };
        Ok(Self {
            endpoints,
            entity_only,
            explicit,
        })
    }

    fn validate_endpoint(self, endpoint: Endpoint) -> Result<()> {
        ensure!(
            !matches!(self.endpoints, RecordEndpoints::None),
            DomainError::new(
                ErrorCode::PipelineTypeMismatch,
                "previous stage has no navigable endpoints"
            )
        );
        ensure!(
            !self.explicit || !endpoint.is_empty(),
            DomainError::new(ErrorCode::PipelineTypeMismatch, self.handoff())
        );
        ensure!(
            self.endpoints.supports(endpoint) && (!self.entity_only || endpoint.is_empty()),
            DomainError::new(
                ErrorCode::PipelineInvalidEndpoint,
                format!("--from {endpoint} is unavailable. {}", self.handoff())
            )
        );
        Ok(())
    }
}

fn validate_stage(
    stage: &Stage,
    input: Option<StageOutput>,
    request: &OperationArgs,
) -> Result<StageOutput> {
    let operation = stage.operation;
    ensure!(
        stage.source_mode.is_none()
            || matches!(operation, Operation::Source | Operation::SearchText),
        DomainError::new(
            ErrorCode::InvalidArgument,
            "this stage does not read selectable source"
        )
    );
    ensure!(
        stage.target.is_empty() || operation == Operation::Trace,
        DomainError::new(
            ErrorCode::InvalidArgument,
            "--target requires a trace stage"
        )
    );
    dispatch::options(operation, stage.algorithm, stage.analysis_world)?;
    hierarchy_options(operation, stage.instantiability, stage.transitive)?;
    ensure!(
        !stage.meta || operation == Operation::Annotations,
        DomainError::new(
            ErrorCode::MetaRequiresAnnotations,
            "--meta requires annotations"
        )
    );
    ensure!(
        stage.direction != Direction::Both || operation == Operation::Overview,
        DomainError::new(
            ErrorCode::InvalidStageDirection,
            "--direction expects in or out"
        )
    );
    if operation == Operation::References && !stage.relation.is_empty() {
        reference_relations(&stage.relation)?;
    }
    ensure!(
        stage.depth <= 32,
        DomainError::new(ErrorCode::DepthBudget, "--depth maximum is 32")
    );
    let output = StageOutput::for_operation(operation)?;
    ensure!(
        operation != Operation::Trace || !stage.target.is_empty(),
        DomainError::new(
            ErrorCode::TraceTargetRequired,
            "set --target on the trace stage"
        )
    );
    if let Some(input) = input {
        ensure!(
            input_contract::stage_consumes_input(operation),
            DomainError::new(
                ErrorCode::PipelineStageDoesNotConsumeInput,
                "use this operation as the first stage"
            )
        );
        input.validate_endpoint(stage.endpoint)?;
        ensure!(
            stage.selector.is_empty(),
            DomainError::new(
                ErrorCode::PipelineSelectorOverridesInput,
                "omit the selector to consume previous results"
            )
        );
    } else {
        match operation {
            Operation::SearchText => ensure!(
                !stage.selector.is_empty(),
                DomainError::new(ErrorCode::TextPatternRequired, "")
            ),
            Operation::SearchComments => codeana_comment_search::validate_query(&stage.selector)?,
            Operation::SearchCode => super::validate_code_search(&stage.selector, request)?,
            Operation::Overview => ensure!(
                stage.selector.is_empty(),
                DomainError::new(
                    ErrorCode::InvalidArgument,
                    "overview does not accept a selector"
                )
            ),
            _ => {}
        }
        ensure!(
            !stage.selector.is_empty()
                || matches!(operation, Operation::SearchCode | Operation::Overview)
                || (!request.signature.is_empty()
                    && !matches!(operation, Operation::SearchText | Operation::SearchComments)),
            DomainError::new(
                ErrorCode::SelectorRequired,
                "supply a selector for the first stage"
            )
        );
        ensure!(
            stage.endpoint.is_empty(),
            DomainError::new(
                ErrorCode::PipelineInvalidEndpoint,
                "--from requires a preceding stage"
            )
        );
    }
    Ok(output)
}

pub(super) fn compile(req: &mut OperationArgs, common: &Filters) -> Result<Vec<CompiledStage>> {
    std::mem::take(&mut req.stages)
        .iter()
        .enumerate()
        .map(|(i, stage)| {
            let mut s = req.clone();
            s.operation = stage.operation;
            s.selector.clone_from(&stage.selector);
            s.source_mode = stage.source_mode;
            s.before = stage.before;
            s.after = stage.after;
            s.owner = stage.owner;
            s.target.clone_from(&stage.target);
            s.search_in = if stage.operation == Operation::SearchCode {
                req.search_in
            } else {
                SearchIn::Names
            };
            s.direction = stage.direction;
            s.relation = stage.relation.clone();
            s.depth = stage.depth;
            s.meta = stage.meta;
            s.instantiability = stage.instantiability;
            s.transitive = stage.transitive;
            s.algorithm = stage.algorithm;
            s.analysis_world = stage.analysis_world;
            s.unique = stage.unique;
            s.max_records = 10000;
            let query = CompiledQuery::compile_with(s, Some(common))
                .with_context(|| PipelineStageIndex(i))?;
            Ok(CompiledStage {
                operation: stage.operation,
                endpoint: stage.endpoint,
                query,
            })
        })
        .collect()
}

pub(super) fn run(
    r: &dyn GraphReader,
    stages: &[CompiledStage],
    source: &mut source::SourceSession<'_>,
    evidence: &mut Evidence,
) -> Result<Vec<Record>> {
    let mut input: Vec<Record> = Vec::new();
    let mut records = Vec::new();
    let mut origins: Vec<Vec<SourceLink>> = Vec::new();
    let mut links = Vec::new();
    let trace = stages.len() > 1
        && stages
            .last()
            .is_some_and(|s| s.operation == Operation::Source);
    for (i, stage) in stages.iter().enumerate() {
        let mut selectors = BTreeMap::<String, Vec<SourceLink>>::new();
        if i == 0 {
            selectors.insert(stage.query.selection.selector.clone(), vec![]);
        } else {
            'rows: for (index, record) in input.iter().enumerate() {
                let endpoints = match record.endpoint(stage.endpoint) {
                    Ok(ids) => ids,
                    Err(e) if trace && e.code == ErrorCode::PipelineEndpointUnavailable => {
                        evidence.semantic = false;
                        evidence.reasons.push("missing_endpoint".into());
                        vec![""]
                    }
                    Err(e) => return Err(e.into()),
                };
                for id in endpoints {
                    if !trace {
                        selectors.entry(id.to_owned()).or_default();
                        continue;
                    }
                    let grouped = match record {
                        Record::Call(call) if stage.endpoint != Endpoint::Site => {
                            call.sites.as_slice()
                        }
                        _ => &[],
                    };
                    let site = match record {
                        Record::Fact(f) if f.fact.kind == codeana_model::FactKind::CallSite => {
                            Some(f.fact.id.as_str())
                        }
                        Record::Dispatch(d) => Some(d.call_site.as_str()),
                        Record::Call(_) if stage.endpoint == Endpoint::Site => Some(id),
                        _ => None,
                    };
                    let sites = grouped
                        .iter()
                        .map(|s| Some(s.as_str()))
                        .chain(grouped.is_empty().then_some(site));
                    for (site, origin) in sites
                        .flat_map(|site| origins[index].iter().map(move |origin| (site, origin)))
                    {
                        let site = site.or(origin.call_site.as_deref());
                        if r.charge(
                            1,
                            (192 + id.len() + site.map_or(0, str::len) + 4 * i) as u64,
                        )
                        .is_err()
                        {
                            break 'rows;
                        }
                        let mut rows = origin.input_rows.clone();
                        rows.push((index + 1) as u32);
                        let site_evidence = match record {
                            Record::Fact(f) => f.site_evidence.as_ref(),
                            Record::Dispatch(d) => d.site_evidence.as_ref(),
                            _ => None,
                        }
                        .or(origin.site_evidence.as_ref())
                        .cloned();
                        let mut link = SourceLink {
                            site_evidence,
                            input_rows: rows,
                            call_site: site.map(str::to_owned),
                            target: id.to_owned(),
                            fragment: None,
                            reason: None,
                            next: None,
                        };
                        if id.is_empty() {
                            link.reason = link
                                .site_evidence
                                .as_ref()
                                .and_then(|s| s.reason.clone())
                                .or_else(|| Some("missing_endpoint".into()));
                            link.next = Some(QueryAction::RefineBranch);
                            links.push(Record::SourceLink(link));
                        } else {
                            selectors.entry(id.to_owned()).or_default().push(link);
                        }
                    }
                }
            }
        }
        records.clear();
        origins.clear();
        if selectors.is_empty() && !r.resource_exhausted() {
            evidence.stages.push(StageEvidence {
                stage: (i + 1) as u32,
                operation: stage.operation,
                skipped: true,
                enumeration: evidence.enumeration,
                semantic: evidence.semantic,
                limits: Vec::new(),
                reasons: vec!["no_input".into()],
                next: None,
            });
            input.clear();
            continue;
        }
        let mut stage_evidence = Evidence::complete();
        let mut selection = stage.query.selection.clone();
        'selectors: for (selector, mut incoming) in selectors {
            if trace && i == 0 {
                incoming.push(SourceLink {
                    site_evidence: None,
                    input_rows: vec![],
                    call_site: None,
                    target: selector.clone(),
                    fragment: None,
                    reason: None,
                    next: None,
                });
            }
            if r.charge(1, selector.len() as u64).is_err() {
                break;
            }
            selection.selector = selector;
            source.track = trace && stage.operation == Operation::Source;
            source.fragments.clear();
            let result = resource_output(
                r,
                super::run_query_inner(r, &stage.query, &selection, source),
            );
            let out = match result {
                Ok(output) => output,
                Err(error)
                    if i > 0
                        && trace
                        && error.downcast_ref::<DomainError>().is_some_and(|e| {
                            matches!(
                                e.code,
                                ErrorCode::SourceUnavailable
                                    | ErrorCode::SourceHashMismatch
                                    | ErrorCode::SymbolNotFound
                                    | ErrorCode::SourceRangeInvalid
                                    | ErrorCode::SourceRangeLine
                                    | ErrorCode::SourceRangeColumn
                                    | ErrorCode::InvalidSourceSpan
                            )
                        }) =>
                {
                    let reason = error.downcast_ref::<DomainError>().unwrap().code.as_str();
                    stage_evidence.semantic = false;
                    evidence.semantic = false;
                    evidence.reasons.push(reason.to_owned());
                    stage_evidence.reasons.push(reason.to_owned());
                    for mut link in incoming {
                        link.reason = Some(reason.to_owned());
                        link.next = Some(QueryAction::RefineBranch);
                        links.push(Record::SourceLink(link));
                    }
                    continue;
                }
                Err(e) => return Err(e.context(PipelineStageIndex(i))),
            };
            if trace {
                if source.track {
                    if out.records.is_empty()
                        && (source.fragments.is_empty() || r.resource_exhausted())
                    {
                        evidence.semantic = false;
                        stage_evidence.semantic = false;
                        for mut link in incoming {
                            link.reason = Some(
                                out.evidence
                                    .limits
                                    .first()
                                    .cloned()
                                    .unwrap_or_else(|| "source_unavailable".into()),
                            );
                            link.next = Some(QueryAction::RefineBranch);
                            links.push(Record::SourceLink(link));
                        }
                    } else {
                        for fragment in &source.fragments {
                            // Lineage was admitted when the selector was built. Reuse those
                            // allocations for the common one-fragment case.
                            if source.fragments.len() == 1 {
                                for mut link in incoming.drain(..) {
                                    link.fragment = Some(fragment.clone());
                                    links.push(Record::SourceLink(link));
                                }
                                break;
                            }
                            for item in &incoming {
                                if r.charge(
                                    1,
                                    (256 + item.target.len()
                                        + item.call_site.as_ref().map_or(0, String::len))
                                        as u64,
                                )
                                .is_err()
                                {
                                    break 'selectors;
                                }
                                let mut link = item.clone();
                                link.fragment = Some(fragment.clone());
                                links.push(Record::SourceLink(link));
                            }
                        }
                    }
                } else if out.records.is_empty() && stage.operation == Operation::Dispatch {
                    evidence.semantic = false;
                    stage_evidence.semantic = false;
                    // Aggregate reasons also contain unrelated file coverage.
                    // Only this selector's limits and result describe its empty dispatch.
                    let limited = r.resource_exhausted() || !out.evidence.limits.is_empty();
                    for mut link in incoming {
                        link.call_site = Some(selection.selector.clone());
                        link.reason = Some(if limited {
                            "computation_limit".into()
                        } else {
                            link.site_evidence
                                .as_ref()
                                .and_then(|site| site.reason.clone())
                                .unwrap_or_else(|| "no_candidates".into())
                        });
                        if let Some(site) = &mut link.site_evidence {
                            site.enumeration = if limited {
                                codeana_model::CandidateEnumeration::Limited
                            } else {
                                codeana_model::CandidateEnumeration::Partial
                            };
                            site.reason = link.reason.clone();
                        }
                        link.next = Some(QueryAction::RefineBranch);
                        links.push(Record::SourceLink(link));
                    }
                } else {
                    let size = incoming
                        .iter()
                        .map(|o| {
                            192 + o.target.len()
                                + o.call_site.as_ref().map_or(0, String::len)
                                + 4 * i
                        })
                        .sum::<usize>();
                    for _ in &out.records {
                        if r.charge(incoming.len() as u64, size as u64).is_err() {
                            break 'selectors;
                        }
                        origins.push(incoming.clone());
                    }
                }
            }
            stage_evidence.merge(&out.evidence);
            evidence.merge(&out.evidence);
            let remaining = 10000usize.saturating_sub(records.len());
            let limited = out.records.len() > remaining;
            records.extend(out.records.into_iter().take(remaining));
            if limited {
                evidence.enumeration = false;
                evidence.limits.push("records".into());
                stage_evidence.enumeration = false;
                stage_evidence.limits.push("records".into());
                record_stage(evidence, &stage_evidence, i, stage.operation);
                skip_after(evidence, stages, i);
                return Ok(if i + 1 == stages.len() {
                    records.extend(links);
                    records
                } else {
                    links
                });
            }
        }
        if r.resource_exhausted() {
            if let Some(b) = r.resource_budget() {
                b.apply(evidence);
                b.apply(&mut stage_evidence);
            }
            record_stage(evidence, &stage_evidence, i, stage.operation);
            skip_after(evidence, stages, i);
            return Ok(if i + 1 == stages.len() {
                records.extend(links);
                records
            } else {
                links
            });
        }
        record_stage(evidence, &stage_evidence, i, stage.operation);
        input = std::mem::take(&mut records);
    }
    input.extend(links);
    Ok(input)
}

fn record_stage(evidence: &mut Evidence, stage: &Evidence, position: usize, operation: Operation) {
    if !stage.enumeration
        || !stage.semantic
        || !stage.reasons.is_empty()
        || !stage.limits.is_empty()
    {
        evidence.stages.push(StageEvidence {
            stage: (position + 1) as u32,
            operation,
            skipped: false,
            enumeration: stage.enumeration,
            semantic: stage.semantic,
            limits: stage.limits.clone(),
            reasons: stage.reasons.clone(),
            next: (!stage.enumeration && !stage.limits.is_empty())
                .then_some(QueryAction::RetryPlan),
        });
    }
}

fn skip_after(evidence: &mut Evidence, stages: &[CompiledStage], position: usize) {
    for (i, stage) in stages.iter().enumerate().skip(position + 1) {
        evidence.stages.push(StageEvidence {
            stage: (i + 1) as u32,
            operation: stage.operation,
            skipped: true,
            enumeration: false,
            semantic: evidence.semantic,
            limits: Vec::new(),
            reasons: vec!["previous_stage_limited".into()],
            next: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeana_model::SourceMode;

    #[test]
    fn stage_diagnostic_keeps_typed_error_and_index_for_the_cli() {
        let request = OperationArgs {
            operation: Operation::Pipeline,
            stages: vec![
                Stage {
                    operation: Operation::Calls,
                    selector: "main".into(),
                    ..Default::default()
                },
                Stage {
                    operation: Operation::Source,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let error = preflight(&request).unwrap_err();
        assert_eq!(
            error.downcast_ref::<DomainError>().unwrap().code,
            ErrorCode::PipelineTypeMismatch
        );
        assert_eq!(error.downcast_ref::<PipelineStageIndex>().unwrap().0, 1);
        let diagnostic = format!("{error:#}");
        assert!(diagnostic.starts_with("pipeline stage 2: PIPELINE_TYPE_MISMATCH"));
        assert!(diagnostic.contains("--from"));
    }

    #[test]
    fn typed_pipeline_rejects_invalid_arguments_without_cli_parsing() {
        let resolve = Stage {
            operation: Operation::Resolve,
            selector: "main".into(),
            ..Default::default()
        };
        let search = Stage {
            operation: Operation::SearchText,
            ..Default::default()
        };
        for (stages, code, index) in [
            (vec![], ErrorCode::PipelineRequired, None),
            (
                vec![Stage {
                    source_mode: Some(SourceMode::Archive),
                    ..resolve.clone()
                }],
                ErrorCode::InvalidArgument,
                Some(0),
            ),
            (
                vec![Stage {
                    target: "greet".into(),
                    ..resolve.clone()
                }],
                ErrorCode::InvalidArgument,
                Some(0),
            ),
            (
                vec![Stage {
                    meta: true,
                    ..resolve.clone()
                }],
                ErrorCode::MetaRequiresAnnotations,
                Some(0),
            ),
            (
                vec![Stage {
                    operation: Operation::Index,
                    ..resolve.clone()
                }],
                ErrorCode::UnsupportedStage,
                Some(0),
            ),
            (
                vec![search.clone()],
                ErrorCode::TextPatternRequired,
                Some(0),
            ),
            (
                vec![Stage {
                    operation: Operation::SearchComments,
                    selector: "!!!".into(),
                    ..Default::default()
                }],
                ErrorCode::CommentQueryEmpty,
                Some(0),
            ),
            (
                vec![Stage {
                    operation: Operation::Overview,
                    ..resolve.clone()
                }],
                ErrorCode::InvalidArgument,
                Some(0),
            ),
            (
                vec![Stage {
                    endpoint: Endpoint::Site,
                    ..resolve.clone()
                }],
                ErrorCode::PipelineInvalidEndpoint,
                Some(0),
            ),
            (
                vec![resolve.clone(), search],
                ErrorCode::PipelineStageDoesNotConsumeInput,
                Some(1),
            ),
            (
                vec![resolve.clone(), resolve],
                ErrorCode::PipelineSelectorOverridesInput,
                Some(1),
            ),
        ] {
            let request = OperationArgs {
                operation: Operation::Pipeline,
                stages,
                signature: "main()".into(),
                ..Default::default()
            };
            let error = preflight(&request).unwrap_err();
            assert_eq!(error.downcast_ref::<DomainError>().unwrap().code, code);
            assert_eq!(
                error
                    .downcast_ref::<PipelineStageIndex>()
                    .map(|stage| stage.0),
                index
            );
        }

        preflight(&OperationArgs {
            operation: Operation::Pipeline,
            stages: vec![Stage {
                operation: Operation::Calls,
                ..Default::default()
            }],
            signature: "main()".into(),
            ..Default::default()
        })
        .unwrap();
    }

    #[test]
    fn dispatch_and_type_relations_can_feed_source_by_target() {
        for operation in [
            Operation::Dispatch,
            Operation::TypeRelations,
            Operation::CallableRelations,
        ] {
            let mut request = OperationArgs {
                operation: Operation::Pipeline,
                stages: vec![
                    Stage {
                        operation,
                        selector: "entry".into(),
                        ..Default::default()
                    },
                    Stage {
                        operation: Operation::Source,
                        endpoint: Endpoint::Target,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            };
            preflight(&request).unwrap();
            request.stages[1].endpoint = Endpoint::Site;
            let error = preflight(&request).unwrap_err();
            assert_eq!(
                error.downcast_ref::<DomainError>().unwrap().code,
                ErrorCode::PipelineInvalidEndpoint
            );
        }
    }
}
