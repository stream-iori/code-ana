//! Language dispatch selection and bounded reads.
use super::{DispatchOptions, Selection, java_dispatch, language_policy, resolve_scoped, select};
use anyhow::{Result, ensure};
use codeana_model::{
    AnalysisWorld, DispatchAlgorithm, DispatchCandidate, DomainError, ErrorCode, Evidence,
    FactFilter, FactKind, GraphAccess, Operation, Record,
};

pub(super) fn options(
    operation: Operation,
    algorithm: DispatchAlgorithm,
    world: AnalysisWorld,
) -> Result<()> {
    ensure!(
        algorithm == DispatchAlgorithm::Default || operation == Operation::Dispatch,
        DomainError::new(ErrorCode::AlgorithmRequiresDispatch, "")
    );
    ensure!(
        world == AnalysisWorld::Default
            || matches!(
                operation,
                Operation::Dispatch | Operation::RuntimeImplementations
            ),
        DomainError::new(ErrorCode::AnalysisWorldRequiresJavaCandidates, "")
    );
    Ok(())
}

pub(super) fn run(
    r: &dyn GraphAccess,
    selection: &Selection,
    req: &DispatchOptions,
    evidence: &mut Evidence,
) -> Result<Vec<Record>> {
    let mut records = Vec::new();
    for root in resolve_scoped(r, selection, false)? {
        ensure!(
            root.kind == FactKind::CallSite,
            DomainError::new(ErrorCode::DispatchRequiresCallSite, "")
        );
        let language = language_policy::require(&root, "dispatch")?;
        if let Some(policy) = language.static_dispatch() {
            ensure!(req.algorithm != DispatchAlgorithm::Cha, policy.cha_error);
            ensure!(
                req.analysis_world == AnalysisWorld::Default,
                DomainError::new(ErrorCode::AnalysisWorldRequiresJavaCandidates, "")
            );
        }
        let targets = select(
            r,
            FactFilter {
                kinds: vec![FactKind::CallTarget],
                parent: Some(root.id.to_string()),
                ..Default::default()
            },
        )?;
        let mut site = super::calls::site_evidence(&root, &targets, r.resource_exhausted());
        let start = records.len();
        let mut local = Evidence::complete();
        if let Some(policy) = language.static_dispatch() {
            if targets.is_empty() {
                local.semantic = false;
                local.reasons.push(format!(
                    "{}_unresolved_call:{}",
                    policy.reason_prefix, root.id
                ));
            }
            for target in targets {
                let exact = target.status == "resolved" && target.declaration_resolved;
                if !exact {
                    local.semantic = false;
                    local.reasons.push(format!(
                        "{}_partial_binding:{}",
                        policy.reason_prefix, target.id
                    ));
                }
                if req.algorithm == codeana_model::DispatchAlgorithm::Exact && !exact {
                    continue;
                }
                records.push(Record::Dispatch(DispatchCandidate {
                    call_site: root.id.to_string(),
                    target: (!target.target.is_empty()).then_some(target.target),
                    binding: Some(target.status),
                    proof: vec![target.id.to_string()],
                    possible: !exact,
                    candidate: Some(if exact { "resolved" } else { "possible" }.into()),
                    algorithm: Some(policy.algorithm.into()),
                    world: target.owner.world.to_string(),
                    ..Default::default()
                }));
            }
        } else {
            records.extend(java_dispatch::dispatch(
                r, selection, req, &root, targets, &mut local,
            )?);
        }
        use codeana_model::CandidateEnumeration;
        let candidates = &mut records[start..];
        let empty = !candidates.iter().any(|row| {
            matches!(row, Record::Dispatch(candidate)
                if candidate.target.is_some() && candidate.executable != Some(false))
        });
        if empty {
            local.semantic = false;
            local.reasons.push(format!("no_candidates:{}", root.id));
        }
        site.enumeration = if r.resource_exhausted() || !local.limits.is_empty() {
            CandidateEnumeration::Limited
        } else if !local.enumeration || !local.semantic {
            CandidateEnumeration::Partial
        } else {
            CandidateEnumeration::Complete
        };
        if let Some(reason) = local.limits.first().or(local.reasons.first()) {
            site.reason = Some(reason.clone());
        }
        for row in candidates {
            if let Record::Dispatch(d) = row {
                d.site_evidence = Some(site.clone());
            }
        }
        evidence.merge(&local);
    }
    Ok(records)
}
