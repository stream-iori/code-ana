//! Bounded typed stage execution; no JSON field lookup or record cloning between stages.
use super::*;
use anyhow::Context;
use std::fmt;

/// Zero-based stage index, mapped to a physical line by the CLI.
#[derive(Debug)]
pub struct PipelineStageIndex(pub usize);

impl fmt::Display for PipelineStageIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "pipeline stage {}", self.0 + 1)
    }
}

pub(super) fn preflight(request: &Request) -> Result<()> {
    ensure!(
        !request.stages.is_empty(),
        DomainError::new(ErrorCode::PipelineRequired, "at least one stage")
    );
    let mut input = StageRecordType::Start;
    for (index, stage) in request.stages.iter().enumerate() {
        input = validate_stage(stage, input, request).with_context(|| PipelineStageIndex(index))?;
    }
    Ok(())
}

fn validate_stage(
    stage: &Stage,
    input: StageRecordType,
    request: &Request,
) -> Result<StageRecordType> {
    let operation = stage.operation;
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
        let selected = overview_relations(&stage.relation).context("--relation")?;
        ensure!(
            selected
                .iter()
                .all(|r| !matches!(r.as_str(), "calls" | "extends" | "implements")),
            DomainError::new(ErrorCode::ReferenceRelationInvalid, "--relation")
        );
    }
    ensure!(
        stage.depth <= 32,
        DomainError::new(ErrorCode::DepthBudget, "--depth maximum is 32")
    );
    ensure!(
        OPERATIONS.contains(&operation.as_str()) && operation != Operation::Pipeline,
        DomainError::new(ErrorCode::UnsupportedStage, operation.to_string())
    );
    ensure!(
        operation != Operation::Trace || !request.target.is_empty(),
        DomainError::new(
            ErrorCode::TraceTargetRequired,
            "set --target on the outer pipeline command"
        )
    );
    if input == StageRecordType::Start {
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
    } else {
        ensure!(
            !matches!(
                operation,
                Operation::SearchCode
                    | Operation::SearchComments
                    | Operation::Overview
                    | Operation::SearchText
            ),
            DomainError::new(
                ErrorCode::PipelineStageDoesNotConsumeInput,
                "use this operation as the first stage"
            )
        );
        ensure!(
            matches!(input, StageRecordType::Entity | StageRecordType::Site)
                || (input == StageRecordType::Edge && !stage.endpoint.is_empty()),
            DomainError::new(
                ErrorCode::PipelineTypeMismatch,
                if input == StageRecordType::Edge {
                    format!("{input} -> {operation}. Select an endpoint with --from")
                } else {
                    format!("{input} -> {operation}")
                }
            )
        );
        ensure!(
            stage.selector.is_empty(),
            DomainError::new(
                ErrorCode::PipelineSelectorOverridesInput,
                "omit the selector to consume previous results"
            )
        );
    }
    ensure!(
        stage.endpoint.is_empty() || matches!(input, StageRecordType::Edge | StageRecordType::Site),
        DomainError::new(
            ErrorCode::PipelineInvalidEndpoint,
            "--from requires a preceding edge or site stage"
        )
    );
    Ok(match operation {
        Operation::Source | Operation::SearchText => StageRecordType::Text,
        Operation::Calls
        | Operation::TypeRelations
        | Operation::CallableRelations
        | Operation::Trace => StageRecordType::Edge,
        Operation::CallSites | Operation::References => StageRecordType::Site,
        _ => StageRecordType::Entity,
    })
}

pub(super) fn run(
    r: &dyn GraphReader,
    req: &Request,
    source: &mut source::SourceSession<'_>,
    evidence: &mut Evidence,
) -> Result<Vec<Record>> {
    let mut input: Vec<Record> = Vec::new();
    let mut records = Vec::new();
    for (i, stage) in req.stages.iter().enumerate() {
        let mut s = req.clone();
        s.operation = stage.operation;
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
        s.stages.clear();
        s.max_records = 10000;
        let selectors = if i == 0 {
            vec![stage.selector.clone()]
        } else {
            let mut selectors = BTreeSet::new();
            for record in &input {
                selectors.extend(
                    record
                        .endpoint(stage.endpoint)?
                        .into_iter()
                        .map(str::to_owned),
                );
            }
            selectors.into_iter().collect()
        };
        records.clear();
        for selector in selectors {
            if r.charge(1, selector.len() as u64).is_err() {
                break;
            }
            s.selector = selector;
            let out = super::run_query(r, &s, source)?;
            evidence.merge(&out.evidence);
            let remaining = 10000usize.saturating_sub(records.len());
            let limited = out.records.len() > remaining;
            records.extend(out.records.into_iter().take(remaining));
            if limited {
                evidence.enumeration = false;
                evidence.limits.push("records".into());
                return Ok(if i + 1 == req.stages.len() {
                    records
                } else {
                    Vec::new()
                });
            }
        }
        if r.resource_exhausted() {
            if let Some(b) = r.resource_budget() {
                b.apply(evidence);
            }
            return Ok(if i + 1 == req.stages.len() {
                records
            } else {
                Vec::new()
            });
        }
        input = std::mem::take(&mut records);
    }
    Ok(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_diagnostic_keeps_typed_error_and_index_for_the_cli() {
        let request = Request {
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
            (vec![search.clone()], ErrorCode::SelectorRequired, Some(0)),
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
            let request = Request {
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

        preflight(&Request {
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
}
