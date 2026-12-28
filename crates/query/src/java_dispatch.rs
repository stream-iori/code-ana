//! JavaDispatchService's receiver/override/default-method rules, using directed
//! reads rather than loading every declaration and hierarchy edge in a project.
use super::{DispatchOptions, Selection, allowed, hierarchy, java_policy, select, work_limit};
use anyhow::{Result, ensure};
use codeana_model::{
    DispatchCandidate, Evidence, Fact, FactFilter, FactKind, GraphAccess, ModeledBinding, Record,
    ResourceBudget, retained_size,
};
use std::collections::{BTreeMap, BTreeSet};

pub(super) mod wiring;

fn kind(fact: &Fact) -> &str {
    fact.attributes
        .element_kind
        .as_ref()
        .map(String::as_str)
        .unwrap_or("")
}
fn is_type(fact: &Fact) -> bool {
    fact.kind == FactKind::Declaration
        && matches!(
            kind(fact),
            "CLASS" | "INTERFACE" | "ENUM" | "RECORD" | "ANNOTATION_TYPE" | "ANONYMOUS_CLASS"
        )
}

fn slot<'a>(method: &'a Fact, declarations: &BTreeMap<String, Fact>) -> Option<&'a str> {
    let owner = declarations.get(&method.declaring_owner)?;
    if !is_type(owner) || owner.signature.is_empty() || owner.owner.world != method.owner.world {
        return None;
    }
    method
        .signature
        .strip_prefix(&owner.signature)?
        .strip_prefix('#')
}

fn modifier(fact: &Fact, name: &str) -> bool {
    fact.attributes.has_modifier(name)
}
fn load(
    reader: &dyn GraphAccess,
    ids: &[String],
    cache: &mut BTreeMap<String, Fact>,
) -> Result<()> {
    let missing = ids
        .iter()
        .filter(|id| !cache.contains_key(*id))
        .cloned()
        .collect::<Vec<_>>();
    for batch in missing.chunks(500) {
        for fact in select(
            reader,
            FactFilter {
                ids: batch.to_vec(),
                ..Default::default()
            },
        )? {
            java_policy::require(&fact)?;
            cache.insert(fact.id.to_string(), fact);
        }
        if reader.resource_exhausted() {
            return Err(ResourceBudget::error().into());
        }
        ensure!(
            cache.len() <= 10000 || reader.resource_budget().is_some(),
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::DispatchDeclarationWorkBudget,
                ""
            )
        );
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct Traversal {
    incoming: bool,
    callable: bool,
    depth: u32,
}

type Graph = BTreeMap<(bool, bool, String), Vec<Fact>>;

fn adjacent_cached(
    reader: &dyn GraphAccess,
    ids: &[String],
    traversal: Traversal,
    graph: &mut Graph,
) -> Result<Vec<Fact>> {
    let missing = ids
        .iter()
        .filter(|id| !graph.contains_key(&(traversal.incoming, traversal.callable, (*id).clone())))
        .cloned()
        .collect::<Vec<_>>();
    let kinds = if traversal.callable {
        &["overrides", "implements_method"][..]
    } else {
        &["extends", "implements"][..]
    };
    let edges = hierarchy::adjacent(reader, &missing, traversal.incoming, kinds)?;
    for id in missing {
        graph.insert((traversal.incoming, traversal.callable, id), vec![]);
    }
    for edge in edges {
        let anchor = if traversal.incoming {
            &edge.target
        } else {
            &edge.source_id
        };
        graph
            .get_mut(&(traversal.incoming, traversal.callable, anchor.clone()))
            .unwrap()
            .push(edge);
    }
    if reader.resource_exhausted() {
        return Err(ResourceBudget::error().into());
    }
    let mut output = Vec::new();
    for id in ids {
        for edge in &graph[&(traversal.incoming, traversal.callable, id.clone())] {
            reader.charge(1, retained_size(edge)?)?;
            output.push(edge.clone());
        }
    }
    Ok(output)
}

fn walk(
    reader: &dyn GraphAccess,
    seed: &str,
    traversal: Traversal,
    evidence: &mut Evidence,
    work: &mut usize,
    cache: &mut BTreeMap<String, Fact>,
    graph: &mut Graph,
) -> Result<BTreeMap<String, Vec<String>>> {
    let Traversal {
        incoming,
        callable,
        depth,
    } = traversal;
    let mut paths = BTreeMap::from([(seed.to_owned(), Vec::new())]);
    let mut frontier = vec![seed.to_owned()];
    for level in 0..=depth.max(1) {
        if frontier.is_empty() {
            break;
        }
        let edges = adjacent_cached(reader, &frontier, traversal, graph)?;
        *work += frontier.len() + edges.len();
        if *work > work_limit(reader) || paths.len() > 10000 {
            evidence.enumeration = false;
            evidence.limits.push("work".into());
            break;
        }
        let endpoints = edges
            .iter()
            .map(|edge| {
                if incoming {
                    edge.source_id.clone()
                } else {
                    edge.target.clone()
                }
            })
            .collect::<Vec<_>>();
        load(reader, &endpoints, cache)?;
        let mut next_frontier = BTreeSet::new();
        for edge in edges {
            let (current, next) = if incoming {
                (&edge.target, &edge.source_id)
            } else {
                (&edge.source_id, &edge.target)
            };
            if paths.contains_key(next) {
                continue;
            }
            if !callable
                && cache
                    .get(next)
                    .is_none_or(|fact| fact.kind != FactKind::Declaration)
            {
                if cache
                    .get(next)
                    .is_none_or(|fact| fact.signature != "java.lang.Object")
                {
                    evidence.semantic = false;
                    evidence
                        .reasons
                        .push("dispatch_hierarchy_incomplete".into());
                }
                continue;
            }
            if level == depth.max(1) {
                evidence.enumeration = false;
                evidence.limits.push("depth".into());
                continue;
            }
            if !edge.evidence_complete || !edge.declaration_resolved {
                evidence.semantic = false;
                evidence
                    .reasons
                    .push("dispatch_hierarchy_incomplete".into());
            }
            let mut path = paths[current].clone();
            path.push(edge.id.to_string());
            paths.insert(next.clone(), path);
            next_frontier.insert(next.clone());
        }
        frontier = next_frontier.into_iter().collect();
    }
    Ok(paths)
}

pub(super) fn candidates(
    reader: &dyn GraphAccess,
    selection: &Selection,
    req: &DispatchOptions,
    site: &Fact,
    binding: &Fact,
    target: Option<&Fact>,
    evidence: &mut Evidence,
) -> Result<Vec<Record>> {
    let Some(target) = target.filter(|fact| fact.kind == FactKind::Declaration) else {
        return Ok(vec![]);
    };
    if target.declaring_owner.is_empty() {
        return Ok(vec![]);
    }
    let mut cache = BTreeMap::from([(target.id.to_string(), target.clone())]);
    load(
        reader,
        std::slice::from_ref(&target.declaring_owner),
        &mut cache,
    )?;
    let receiver_name = site
        .attributes
        .receiver_static_type
        .as_ref()
        .or(binding.attributes.receiver_static_type.as_ref())
        .map(String::as_str);
    let mut receiver = target.declaring_owner.clone();
    if let Some(name) = receiver_name.filter(|name| !name.is_empty()) {
        let name = name.split('<').next().unwrap();
        load(reader, &[name.to_owned()], &mut cache)?;
        if cache.get(name).is_some_and(is_type) {
            receiver = name.into();
        } else {
            let matches = select(
                reader,
                FactFilter {
                    kinds: vec![FactKind::Declaration],
                    signature: Some(name.into()),
                    world: Some(site.owner.world.to_string()),
                    ..Default::default()
                },
            )?
            .into_iter()
            .filter(is_type)
            .collect::<Vec<_>>();
            if matches.len() == 1 {
                java_policy::require(&matches[0])?;
                receiver = matches[0].id.to_string();
                cache.insert(receiver.clone(), matches[0].clone());
            } else {
                evidence.semantic = false;
                evidence.reasons.push(
                    if matches.is_empty() {
                        "dispatch_receiver_unresolved"
                    } else {
                        "dispatch_receiver_ambiguous"
                    }
                    .into(),
                );
                return Ok(vec![]);
            }
        }
    }
    let mut work = 0;
    let mut graph = Graph::new();
    let callable = walk(
        reader,
        &target.id,
        Traversal {
            incoming: true,
            callable: true,
            depth: req.depth,
        },
        evidence,
        &mut work,
        &mut cache,
        &mut graph,
    )?;
    let runtime = walk(
        reader,
        &receiver,
        Traversal {
            incoming: true,
            callable: false,
            depth: req.depth,
        },
        evidence,
        &mut work,
        &mut cache,
        &mut graph,
    )?;
    // Prime upward adjacency and methods for the entire relevant type closure
    // in 500-endpoint batches. Per-runtime precedence then uses only the cache.
    let upward = Traversal {
        incoming: false,
        callable: false,
        depth: req.depth,
    };
    let mut all_types = runtime.keys().cloned().collect::<BTreeSet<_>>();
    let mut frontier = all_types.iter().cloned().collect::<Vec<_>>();
    for _ in 0..=req.depth.max(1) {
        if frontier.is_empty() {
            break;
        }
        let edges = adjacent_cached(reader, &frontier, upward, &mut graph)?;
        work += frontier.len() + edges.len();
        ensure!(
            work <= work_limit(reader),
            codeana_model::DomainError::new(codeana_model::ErrorCode::DispatchWorkBudget, "")
        );
        let endpoints = edges
            .iter()
            .map(|edge| edge.target.clone())
            .collect::<Vec<_>>();
        load(reader, &endpoints, &mut cache)?;
        frontier = endpoints
            .into_iter()
            .filter(|id| {
                cache
                    .get(id)
                    .is_some_and(|fact| fact.kind == FactKind::Declaration)
                    && all_types.insert(id.clone())
            })
            .collect();
    }
    let mut method_owners = BTreeSet::new();
    for batch in all_types.into_iter().collect::<Vec<_>>().chunks(500) {
        let methods = select(
            reader,
            FactFilter {
                kinds: vec![FactKind::Declaration],
                declaring_owners: batch.to_vec(),
                ..Default::default()
            },
        )?;
        work += methods.len();
        ensure!(
            work <= work_limit(reader),
            codeana_model::DomainError::new(codeana_model::ErrorCode::DispatchWorkBudget, "")
        );
        for method in methods.into_iter().filter(|fact| kind(fact) == "METHOD") {
            java_policy::require(&method)?;
            cache.insert(method.id.to_string(), method);
        }
        method_owners.extend(batch.iter().cloned());
        if reader.resource_exhausted() {
            return Err(ResourceBudget::error().into());
        }
        ensure!(
            cache.len() <= 10000 || reader.resource_budget().is_some(),
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::DispatchDeclarationWorkBudget,
                ""
            )
        );
    }
    let support = wiring::lookup(reader, site, &cache)?;
    let mut output = BTreeMap::new();
    for (runtime_id, runtime_proof) in runtime {
        if cache
            .get(&runtime_id)
            .is_none_or(|fact| hierarchy::instantiability(fact).0 != "yes")
        {
            continue;
        }
        let ancestry = walk(
            reader,
            &runtime_id,
            Traversal {
                incoming: false,
                callable: false,
                depth: req.depth,
            },
            evidence,
            &mut work,
            &mut cache,
            &mut graph,
        )?;
        let missing = ancestry
            .keys()
            .filter(|id| !method_owners.contains(*id))
            .cloned()
            .collect::<Vec<_>>();
        for batch in missing.chunks(500) {
            let methods = select(
                reader,
                FactFilter {
                    kinds: vec![FactKind::Declaration],
                    declaring_owners: batch.to_vec(),
                    ..Default::default()
                },
            )?;
            work += methods.len();
            ensure!(
                work <= work_limit(reader),
                codeana_model::DomainError::new(codeana_model::ErrorCode::DispatchWorkBudget, "")
            );
            for method in methods.into_iter().filter(|fact| kind(fact) == "METHOD") {
                java_policy::require(&method)?;
                cache.insert(method.id.to_string(), method);
            }
            method_owners.extend(batch.iter().cloned());
            ensure!(
                cache.len() <= 10000 || reader.resource_budget().is_some(),
                codeana_model::DomainError::new(
                    codeana_model::ErrorCode::DispatchDeclarationWorkBudget,
                    ""
                )
            );
        }
        let target_slot = slot(target, &cache);
        let matching = cache
            .values()
            .filter(|method| {
                kind(method) == "METHOD"
                    && ancestry.contains_key(&method.declaring_owner)
                    && !modifier(method, "static")
                    && !modifier(method, "private")
                    && (callable.contains_key(method.id.as_str())
                        || (target_slot.is_some() && slot(method, &cache) == target_slot))
            })
            .cloned()
            .collect::<Vec<_>>();
        let mut classes = matching
            .iter()
            .filter(|method| {
                cache
                    .get(&method.declaring_owner)
                    .is_some_and(|parent| kind(parent) != "INTERFACE")
            })
            .collect::<Vec<_>>();
        classes.sort_by_key(|method| (ancestry[&method.declaring_owner].len(), &method.id));
        let implementations = if let Some(nearest) = classes.first() {
            if modifier(nearest, "abstract") {
                vec![]
            } else {
                vec![(*nearest).clone()]
            }
        } else {
            let mut defaults = Vec::new();
            for candidate in &matching {
                let mut shadowed = false;
                for other in &matching {
                    if candidate.id == other.id {
                        continue;
                    }
                    if walk(
                        reader,
                        &other.declaring_owner,
                        Traversal {
                            incoming: false,
                            callable: false,
                            depth: req.depth,
                        },
                        evidence,
                        &mut work,
                        &mut cache,
                        &mut graph,
                    )?
                    .contains_key(&candidate.declaring_owner)
                    {
                        shadowed = true;
                        break;
                    }
                }
                if !shadowed && !modifier(candidate, "abstract") {
                    defaults.push(candidate.clone());
                }
            }
            if defaults.len() > 1 {
                evidence.semantic = false;
                evidence.reasons.push("dispatch_default_ambiguous".into());
            }
            defaults
        };
        for implementation in implementations {
            if implementation.id == target.id || !allowed(reader, selection, &implementation) {
                continue;
            }
            let mut proof = vec![binding.id.to_string()];
            proof.extend(
                callable
                    .get(implementation.id.as_str())
                    .into_iter()
                    .flatten()
                    .cloned(),
            );
            let mut type_proof = runtime_proof.clone();
            type_proof.extend(ancestry[&implementation.declaring_owner].clone());
            let mut unique = BTreeSet::new();
            type_proof.retain(|edge| unique.insert(edge.clone()));
            let record = output
                .entry(implementation.id.to_string())
                .or_insert(Record::Dispatch(DispatchCandidate {
                    call_site: site.id.to_string(),
                    target: Some(implementation.id.to_string()),
                    proof,
                    type_proof: Some(type_proof),
                    possible: true,
                    candidate: Some("possible".into()),
                    executable: Some(true),
                    algorithm: Some("CHA".into()),
                    analysis_world: Some(if req.analysis_world.is_empty() {
                        "workspace-open".into()
                    } else {
                        req.analysis_world.to_string()
                    }),
                    world: implementation.owner.world.to_string(),
                    ..Default::default()
                }));
            if let (Record::Dispatch(candidate), Some(wires)) = (record, support.get(&runtime_id)) {
                candidate.wiring.extend_from_slice(wires);
            }
        }
    }
    Ok(output.into_values().collect())
}

pub(super) fn dispatch(
    r: &dyn GraphAccess,
    selection: &Selection,
    req: &DispatchOptions,
    root: &Fact,
    targets: Vec<Fact>,
    evidence: &mut Evidence,
) -> Result<Vec<Record>> {
    let mut records = Vec::new();
    if targets.is_empty() {
        evidence.semantic = false;
        evidence
            .reasons
            .push(format!("missing_dispatch_targets:{}", root.id));
    }
    for t in targets {
        if t.status == "possible" && !t.target.is_empty() {
            evidence.semantic = false;
            let reason = if t.origin == "reflection_model" {
                "reflection_lookup_candidate"
            } else {
                "modeled_binding"
            };
            evidence.reasons.push(format!("{reason}:{}", t.id));
            let basis = if t.origin == "reflection_model" {
                t.attributes
                    .call_kind
                    .as_ref()
                    .or(t.attributes.via.as_ref())
            } else {
                t.attributes
                    .via
                    .as_ref()
                    .or(t.attributes.recovery_input.as_ref())
            };
            records.push(Record::Dispatch(DispatchCandidate {
                call_site: root.id.to_string(),
                target: Some(t.target.clone()),
                binding: Some(t.status.clone()),
                binding_origin: Some(t.origin.clone()),
                modeled: Some(ModeledBinding {
                    operation: t
                        .attributes
                        .operation
                        .as_ref()
                        .map(String::as_str)
                        .map(str::to_owned),
                    basis: basis.cloned(),
                    recovery_phase: t.attributes.recovery_phase.as_ref().copied(),
                }),
                proof: vec![t.id.to_string()],
                possible: true,
                world: t.owner.world.to_string(),
                ..Default::default()
            }));
            continue;
        }
        if t.status != "resolved" || !t.declaration_resolved || t.target.is_empty() {
            evidence.semantic = false;
            evidence
                .reasons
                .push(format!("unresolved_binding:{}", t.id));
            records.push(Record::Dispatch(DispatchCandidate {
                call_site: root.id.to_string(),
                binding: Some(t.status),
                proof: vec![t.id.to_string()],
                possible: false,
                world: t.owner.world.to_string(),
                ..Default::default()
            }));
            continue;
        }
        if !t.evidence_complete {
            evidence.semantic = false;
            evidence.reasons.push(format!("binding:{}", t.id));
        }
        let declaration = select(
            r,
            FactFilter {
                ids: vec![t.target.clone()],
                ..Default::default()
            },
        )?
        .into_iter()
        .next();
        if let Some(declaration) = &declaration {
            java_policy::require(declaration)?;
        }
        let modifiers = declaration
            .as_ref()
            .and_then(|fact| fact.attributes.modifiers.as_ref());
        let has_modifier =
            |name: &str| modifiers.is_some_and(|items| items.iter().any(|item| item == name));
        let mut owner_valid = false;
        let class_final = if let Some(parent) = declaration
            .as_ref()
            .filter(|fact| !fact.declaring_owner.is_empty())
        {
            let owner = select(
                r,
                FactFilter {
                    kinds: vec![FactKind::Declaration],
                    ids: vec![parent.declaring_owner.clone()],
                    world: Some(parent.owner.world.to_string()),
                    ..Default::default()
                },
            )?;
            if let [owner] = owner.as_slice()
                && is_type(owner)
            {
                java_policy::require(owner)?;
                owner_valid = true;
                owner.attributes.has_modifier("final")
            } else {
                false
            }
        } else {
            declaration
                .as_ref()
                .and_then(|fact| fact.attributes.binary_class.as_ref())
                .and_then(|class| class.access)
                .is_some_and(|access| access & 0x0010 != 0)
        };
        let mechanism = root
            .attributes
            .mechanism
            .as_ref()
            .map(String::as_str)
            .unwrap_or("");
        let exact = req.algorithm == codeana_model::DispatchAlgorithm::Exact
            || mechanism == "constructor"
            || root.attributes.reference_mode.as_ref().map(String::as_str) == Some("NEW")
            || root.name.starts_with("super.")
            || has_modifier("static")
            || has_modifier("private")
            || has_modifier("final")
            || class_final;
        records.push(Record::Dispatch(DispatchCandidate {
            call_site: root.id.to_string(),
            target: Some(t.target.clone()),
            binding: Some(t.status.clone()),
            proof: vec![t.id.to_string()],
            possible: !exact,
            world: t.owner.world.to_string(),
            candidate: Some("resolved".into()),
            algorithm: Some(if exact { "exact" } else { "CHA" }.into()),
            executable: declaration
                .as_ref()
                .filter(|d| d.kind == FactKind::Declaration)
                .map(|_| !has_modifier("abstract")),
            analysis_world: Some(if req.analysis_world.is_empty() {
                "workspace-open".into()
            } else {
                req.analysis_world.to_string()
            }),
            ..Default::default()
        }));
        if exact {
            continue;
        }
        if !owner_valid {
            evidence.semantic = false;
            let reason = declaration
                .as_ref()
                .and_then(|d| d.attributes.owner_issue.as_ref())
                .map(String::as_str)
                .unwrap_or("owner_unresolved");
            evidence.reasons.push(reason.into());
            continue;
        }
        records.extend(candidates(
            r,
            selection,
            req,
            root,
            &t,
            declaration.as_ref(),
            evidence,
        )?);
        if req.analysis_world != codeana_model::AnalysisWorld::WorkspaceClosed {
            evidence.semantic = false;
            evidence.reasons.push("open_world_dispatch".into());
        }
    }
    Ok(records)
}
