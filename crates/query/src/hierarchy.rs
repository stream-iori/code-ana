//! Directed, bounded hierarchy traversal. Scope selects the seed; descendants
//! can originate in any captured module, matching incoming-call semantics.
use super::{
    Hierarchy, RuntimeOptions, Selection, allowed, java_policy, language_policy, select, work_limit,
};
use anyhow::{Result, bail, ensure};
use codeana_model::{
    Evidence, Fact, FactFilter, FactKind, FactRecord, GraphAccess, LanguagePolicy, Record,
    RuntimeImplementation, retained_size,
};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn adjacent(
    reader: &dyn GraphAccess,
    ids: &[String],
    incoming: bool,
    kinds: &[&str],
) -> Result<Vec<Fact>> {
    let mut output = Vec::new();
    for batch in ids.chunks(500) {
        for kind in kinds {
            output.extend(select(
                reader,
                FactFilter {
                    kinds: vec![FactKind::Relation],
                    parents: if incoming { vec![] } else { batch.to_vec() },
                    targets: if incoming { batch.to_vec() } else { vec![] },
                    relation: Some((*kind).into()),
                    ..Default::default()
                },
            )?);
            ensure!(
                output.len() <= work_limit(reader),
                codeana_model::DomainError::new(codeana_model::ErrorCode::HierarchyWorkBudget, "")
            );
        }
    }
    output.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(output)
}

fn limit(evidence: &mut Evidence, name: &str) {
    evidence.enumeration = false;
    evidence.limits.push(name.into());
}

pub(super) fn instantiability(fact: &Fact) -> (&'static str, &'static str) {
    match LanguagePolicy::lookup(fact.attributes.language.as_ref().map(String::as_str)) {
        Some(LanguagePolicy::Java) => java_policy::instantiability(fact),
        Some(LanguagePolicy::Python) => ("unknown", "python.runtime_instantiability_unknown"),
        Some(LanguagePolicy::Go) => ("unknown", "go.runtime_instantiability_unknown"),
        Some(LanguagePolicy::Rust) => ("unknown", "rust.runtime_instantiability_unknown"),
        Some(LanguagePolicy::JavaScript) => {
            ("unknown", "javascript.runtime_instantiability_unknown")
        }
        Some(LanguagePolicy::TypeScript) => {
            ("unknown", "typescript.runtime_instantiability_unknown")
        }
        None => ("unknown", "language.runtime_instantiability_unsupported"),
    }
}

pub(super) fn runtime(
    reader: &dyn GraphAccess,
    req: &RuntimeOptions,
    roots: Vec<Fact>,
    evidence: &mut Evidence,
) -> Result<Vec<Record>> {
    let mut output = BTreeMap::new();
    let mut work = 0usize;
    let filter = if req.instantiability.is_empty() {
        "yes"
    } else {
        &req.instantiability
    };
    let world = if req.analysis_world.is_empty() {
        "workspace-open"
    } else {
        &req.analysis_world
    };
    if world != "workspace-closed" {
        evidence.semantic = false;
        evidence.reasons.push("static_candidates_open_world".into());
    }
    for root in roots {
        if let Some(error) =
            language_policy::require(&root, "runtime-implementations")?.runtime_error()
        {
            bail!(error);
        }
        ensure!(
            root.is_public_entity()
                && (root.attributes.entity_kind.as_ref().map(String::as_str) == Some("type")
                    || matches!(
                        root.attributes.element_kind.as_ref().map(String::as_str),
                        Some(
                            "CLASS"
                                | "INTERFACE"
                                | "ANNOTATION"
                                | "ANNOTATION_TYPE"
                                | "ENUM"
                                | "RECORD"
                                | "ANONYMOUS_CLASS"
                        )
                    )),
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::RuntimeImplementationsRequiresType,
                ""
            )
        );
        let mut visited = BTreeSet::from([root.id.to_string()]);
        let mut frontier = BTreeMap::from([(root.id.to_string(), Vec::<String>::new())]);
        for depth in 1..=req.depth.max(1) {
            let ids = frontier.keys().cloned().collect::<Vec<_>>();
            if ids.is_empty() {
                break;
            }
            let edges = adjacent(reader, &ids, true, &["extends", "implements"])?;
            work += ids.len() + edges.len();
            if work > work_limit(reader) {
                limit(evidence, "work");
                return Ok(output.into_values().collect());
            }
            let mut next = BTreeMap::new();
            for edge in edges {
                if visited.contains(&edge.source_id) {
                    continue;
                }
                if visited.len() > 10000 {
                    limit(evidence, "work");
                    return Ok(output.into_values().collect());
                }
                visited.insert(edge.source_id.clone());
                if reader
                    .charge(
                        1,
                        retained_size(&frontier[&edge.target])? + edge.id.len() as u64,
                    )
                    .is_err()
                {
                    return Ok(output.into_values().collect());
                }
                let mut proof = frontier[&edge.target].clone();
                proof.push(edge.id.to_string());
                next.insert(edge.source_id, proof);
            }
            let children = next.keys().cloned().collect::<Vec<_>>();
            for batch in children.chunks(500) {
                for fact in select(
                    reader,
                    FactFilter {
                        ids: batch.to_vec(),
                        ..Default::default()
                    },
                )? {
                    if !fact.is_public_entity() {
                        continue;
                    }
                    let (state, reason) = instantiability(&fact);
                    if filter != "all" && filter != state {
                        continue;
                    }
                    let id = fact.id.to_string();
                    let record = Record::Fact(Box::new(FactRecord {
                        reference_width: 0,
                        site_evidence: None,
                        call_targets: Vec::new(),
                        comment_hits: Vec::new(),
                        fact,
                        depth: None,
                        runtime_implementation: Some(RuntimeImplementation {
                            instantiability: state.into(),
                            reason: reason.into(),
                            world: world.into(),
                            proof: next[&id].clone(),
                            depth,
                        }),
                    }));
                    output.entry(id).or_insert(record);
                }
            }
            frontier = next;
        }
        if !frontier.is_empty() {
            let ids = frontier.keys().cloned().collect::<Vec<_>>();
            if adjacent(reader, &ids, true, &["extends", "implements"])?
                .iter()
                .any(|edge| !visited.contains(&edge.source_id))
            {
                limit(evidence, "depth");
            }
        }
    }
    Ok(output.into_values().collect())
}

pub(super) fn relations(
    reader: &dyn GraphAccess,
    selection: &Selection,
    req: &Hierarchy,
    roots: Vec<Fact>,
    evidence: &mut Evidence,
) -> Result<Vec<Record>> {
    let kinds: &[&str] = match req.type_relations {
        true if req.relation == "wires_possible" => &["wires_possible"],
        true => &["extends", "implements"],
        _ => &["overrides", "implements_method"],
    };
    let selected = if req.relation.is_empty() {
        kinds.to_vec()
    } else {
        vec![req.relation.as_str()]
    };
    let incoming = req.direction == codeana_model::Direction::Incoming;
    let mut frontier = roots
        .into_iter()
        .map(|root| root.id.to_string())
        .collect::<BTreeSet<_>>();
    let mut visited = frontier.clone();
    let mut output = BTreeMap::new();
    let mut work = 0;
    for depth in 1..=if req.transitive { req.depth.max(1) } else { 1 } {
        if frontier.is_empty() {
            break;
        }
        let ids = frontier.iter().cloned().collect::<Vec<_>>();
        let edges = adjacent(reader, &ids, incoming, &selected)?;
        work += ids.len() + edges.len();
        if work > work_limit(reader) {
            limit(evidence, "work");
            break;
        }
        let mut next = BTreeSet::new();
        for edge in edges {
            if !incoming && !allowed(reader, selection, &edge) {
                continue;
            }
            if output.len() >= 10000 && !output.contains_key(edge.id.as_str()) {
                limit(evidence, "work");
                return Ok(output.into_values().collect());
            }
            let endpoint = if incoming {
                &edge.source_id
            } else {
                &edge.target
            };
            if visited.insert(endpoint.clone()) {
                next.insert(endpoint.clone());
            }
            if edge.relation == "wires_possible" {
                evidence.semantic = false;
                evidence.reasons.push(
                    if edge.attributes.via.as_ref().map(String::as_str)
                        == Some("xml_configuration")
                    {
                        "static_xml_configuration_open_world"
                    } else {
                        "static_injection_candidates_open_world"
                    }
                    .into(),
                );
            }
            if !edge.evidence_complete || !edge.declaration_resolved {
                evidence.semantic = false;
                evidence.reasons.push(format!("relation:{}", edge.id));
            }
            let id = edge.id.to_string();
            let record = Record::Fact(Box::new(FactRecord {
                reference_width: 0,
                site_evidence: None,
                call_targets: Vec::new(),
                comment_hits: Vec::new(),
                fact: edge,
                depth: req.transitive.then_some(depth),
                runtime_implementation: None,
            }));
            output.entry(id).or_insert(record);
        }
        frontier = next;
    }
    if req.transitive && !frontier.is_empty() {
        let ids = frontier.into_iter().collect::<Vec<_>>();
        if adjacent(reader, &ids, incoming, &selected)?
            .iter()
            .any(|edge| {
                (incoming || allowed(reader, selection, edge))
                    && !output.contains_key(edge.id.as_str())
            })
        {
            limit(evidence, "depth");
        }
    }
    Ok(output.into_values().collect())
}
