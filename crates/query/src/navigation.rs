//! Query operation implementation over narrow read capabilities.
use super::{
    Occurrence, Selection, allowed, annotations, language_policy, reference_relations,
    resolve_scoped, select, values,
};
use anyhow::{Result, ensure};
use codeana_model::{
    AnnotationQueryReader, Direction, DomainError, ErrorCode, Evidence, Fact, FactFilter, FactKind,
    GraphAccess, LanguagePolicy, Record,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub(super) fn resolve(
    r: &dyn GraphAccess,
    req: &Selection,
    _evidence: &mut Evidence,
) -> Result<Vec<Record>> {
    Ok(values(resolve_scoped(r, req, true)?))
}

pub(super) fn structure(
    r: &dyn GraphAccess,
    req: &Selection,
    max_depth: u32,
    evidence: &mut Evidence,
) -> Result<Vec<Record>> {
    let mut records = Vec::new();
    let roots = resolve_scoped(r, req, false)?;
    let mut queue: VecDeque<_> = roots.into_iter().map(|f| (f, 0)).collect();
    let mut seen = BTreeSet::new();
    while !queue.is_empty() {
        let mut frontier = Vec::new();
        for _ in 0..500 {
            let Some((fact, depth)) = queue.pop_front() else {
                break;
            };
            if !seen.insert(fact.id.to_string()) {
                continue;
            }
            frontier.push((fact.id.to_string(), depth));
            if allowed(r, req, &fact) {
                records.push(fact.into());
            }
        }
        if seen.len() > 10000 || records.len() > 10000 {
            evidence.enumeration = false;
            evidence.limits.push("work".into());
            break;
        }
        if frontier.is_empty() {
            continue;
        }
        let depth_by_id: BTreeMap<_, _> = frontier.into_iter().collect();
        let children = select(
            r,
            FactFilter {
                kinds: vec![FactKind::Declaration, FactKind::Facet],
                parents: depth_by_id.keys().cloned().collect(),
                ..Default::default()
            },
        )?;
        for child in children.into_iter().filter(Fact::is_public_entity) {
            let depth = *depth_by_id.get(&child.parent).unwrap_or(&0);
            if seen.contains(child.id.as_str()) {
                continue;
            }
            if depth >= max_depth.max(1) {
                evidence.enumeration = false;
                evidence.limits.push("depth".into());
            } else {
                queue.push_back((child, depth + 1));
            }
        }
    }
    Ok(records)
}

pub(super) fn occurrences(
    r: &dyn AnnotationQueryReader,
    req: &Selection,
    kind: &Occurrence,
    evidence: &mut Evidence,
) -> Result<Vec<Record>> {
    let mut records = Vec::new();
    let roots = resolve_scoped(r, req, false)?;
    let mut seen = BTreeSet::new();
    for f in roots {
        let hits = match kind {
            Occurrence::References {
                direction,
                relation,
            } => {
                let outgoing = *direction == codeana_model::Direction::Outgoing;
                let base = FactFilter {
                    kinds: if relation.is_empty() {
                        vec![FactKind::Reference]
                    } else {
                        vec![FactKind::Reference, FactKind::Relation]
                    },
                    parent: outgoing.then(|| f.id.to_string()),
                    target: (!outgoing).then(|| f.id.to_string()),
                    ..Default::default()
                };
                if relation.is_empty() {
                    select(r, base)?
                } else {
                    let mut hits = Vec::new();
                    for relation in reference_relations(relation)? {
                        hits.extend(select(
                            r,
                            FactFilter {
                                relation: Some(relation),
                                ..base.clone()
                            },
                        )?);
                    }
                    hits
                }
            }
            Occurrence::Annotations { meta } => {
                ensure!(
                    language_policy::require(&f, "annotations")? == LanguagePolicy::Java,
                    DomainError::new(
                        ErrorCode::LanguageQueryCapabilityUnsupported,
                        "operation=annotations"
                    )
                );
                let direct = select(
                    r,
                    FactFilter {
                        kinds: vec![FactKind::Facet],
                        parent: Some(f.id.to_string()),
                        relation: Some("java.annotation".into()),
                        ..Default::default()
                    },
                )?;
                if *meta {
                    annotations::expand(r, direct, evidence)?
                } else {
                    direct
                }
            }
            Occurrence::CallSites(direction) => {
                if *direction == codeana_model::Direction::Incoming {
                    let targets = select(
                        r,
                        FactFilter {
                            kinds: vec![FactKind::CallTarget],
                            target: Some(f.id.to_string()),
                            ..Default::default()
                        },
                    )?;
                    let mut sites = Vec::new();
                    for chunk in targets.chunks(500) {
                        sites.extend(select(
                            r,
                            FactFilter {
                                kinds: vec![FactKind::CallSite],
                                ids: chunk.iter().map(|t| t.parent.clone()).collect(),
                                ..Default::default()
                            },
                        )?);
                    }
                    sites
                } else {
                    select(
                        r,
                        FactFilter {
                            kinds: vec![FactKind::CallSite],
                            parent: Some(f.id.to_string()),
                            ..Default::default()
                        },
                    )?
                }
            }
        };
        let include_incoming = match kind {
            Occurrence::References { direction, .. } => {
                direction.is_empty() || *direction == Direction::Incoming
            }
            Occurrence::CallSites(direction) => *direction == Direction::Incoming,
            Occurrence::Annotations { .. } => false,
        };
        for f in hits {
            if seen.insert(f.id.to_string()) && (include_incoming || allowed(r, req, &f)) {
                records.push(f.into());
            }
        }
    }
    Ok(records)
}
