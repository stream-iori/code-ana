use super::*;
use binding::{Basis, Check, Target};
use codeana_model::compare::{Anchor, BindingKind};
use codeana_storage::ReadContext;
use std::collections::BTreeSet;

pub(super) struct Live {
    pub endpoint: Endpoint,
    pub revision: String,
    pub reader: ReadContext,
}

#[derive(Clone, Serialize)]
pub(super) struct Graph {
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    pub matched_endpoints: Vec<Endpoint>,
    pub unobserved_endpoints: Vec<Endpoint>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
}

pub(super) fn pin(
    graph_read: Option<(&Store, &ResourceBudget)>,
    project: &str,
    page: &Page,
    cancel: &CancellationToken,
) -> (Graph, Option<Live>) {
    let result = (|| {
        let (store, budget) =
            graph_read.context(DomainError::new(ErrorCode::DaemonUnavailable, ""))?;
        if page.previous_revision.as_deref() == Some("-") {
            return Err(DomainError::new(ErrorCode::CompareCommitNotIndexed, "").into());
        }
        let commits = [&page.commits.before[..], &page.commits.after[..]];
        let (commit, lease) = store.pin_comparison_revision(
            project,
            commits,
            page.previous_revision.as_deref(),
            budget,
        )?;
        let revision = lease.revision().id.clone();
        let stale = lease.stale();
        let cancel = cancel.clone();
        let reader = store.read_query_lease(
            lease,
            budget.clone(),
            Arc::new(move || cancel.is_cancelled()),
        )?;
        let matched_endpoints = Endpoint::ALL
            .into_iter()
            .filter(|e| page.commits.at(*e) == commit)
            .collect::<Vec<_>>();
        Ok::<_, anyhow::Error>((matched_endpoints, revision, stale, reader))
    })();
    match result {
        Ok((matched_endpoints, revision, stale, reader)) => (
            Graph {
                state: "observed_current",
                reason: None,
                revision: Some(revision.clone()),
                profile: Some(reader.revision().profile.clone()),
                unobserved_endpoints: Endpoint::ALL
                    .into_iter()
                    .filter(|e| !matched_endpoints.contains(e))
                    .collect(),
                matched_endpoints: matched_endpoints.clone(),
                stale,
            },
            Some(Live {
                endpoint: *matched_endpoints.last().expect("matched endpoint"),
                revision,
                reader,
            }),
        ),
        Err(error) => (
            Graph {
                state: "unknown",
                reason: Some(if graph_read.is_none() {
                    "no_active_graph".into()
                } else {
                    codeana_contracts::diagnostics::error_code(&error).to_ascii_lowercase()
                }),
                revision: None,
                profile: None,
                matched_endpoints: vec![],
                unobserved_endpoints: Endpoint::ALL.to_vec(),
                stale: false,
            },
            None,
        ),
    }
}

#[derive(Serialize)]
pub(super) struct Observations {
    pub state: &'static str,
    pub relations: Vec<Relation>,
    pub limited: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verify_candidate: Option<codeana_model::compare::Verification>,
}

#[derive(Serialize)]
pub(super) struct Relation {
    pub relation: String,
    pub path: String,
    pub world: String,
    pub range: Option<SourceRange>,
    pub target: String,
    pub status: String,
    pub direction: &'static str,
}

fn relation(fact: &Fact, direction: &'static str) -> Relation {
    Relation {
        relation: fact.relation.clone(),
        path: fact.source.clone(),
        world: fact.owner.world.to_string(),
        range: fact.attributes.source_range.as_ref().cloned(),
        target: fact.target.clone(),
        status: fact.status.as_str().into(),
        direction,
    }
}

impl Live {
    pub(super) fn observe(&self, file: &source::FileChange) -> Result<Option<Observations>> {
        let Some(path) = file.path(self.endpoint) else {
            return Ok(None);
        };
        if !self
            .reader
            .manifest()
            .files
            .iter()
            .any(|s| s.path == path && !s.language.is_empty() && !s.auxiliary)
        {
            return Ok(None);
        }
        let nodes = self.reader.scan_bounded(
            &FactFilter {
                kinds: vec![FactKind::Declaration],
                source: Some(path.into()),
                ..Default::default()
            },
            "",
            97,
        )?;
        let targets = nodes
            .records
            .into_iter()
            .map(|f| f.id.to_string())
            .collect::<Vec<_>>();
        let kinds = vec![FactKind::CallTarget, FactKind::Relation];
        let inbound = if targets.is_empty() || self.reader.resource_exhausted() {
            None
        } else {
            Some(self.reader.scan_bounded(
                &FactFilter {
                    kinds: kinds.clone(),
                    targets,
                    ..Default::default()
                },
                "",
                9,
            )?)
        };
        let outgoing = if self.reader.resource_exhausted() {
            None
        } else {
            Some(self.reader.scan_bounded(
                &FactFilter {
                    kinds,
                    source: Some(path.into()),
                    ..Default::default()
                },
                "",
                9,
            )?)
        };
        let limited = !nodes.complete
            || inbound.as_ref().is_some_and(|r| !r.complete)
            || outgoing.as_ref().is_none_or(|r| !r.complete);
        let mut relations = Vec::new();
        let mut seen = BTreeSet::new();
        let mut verify_candidate = None;
        for (direction, facts) in [
            ("incoming", inbound.map_or_else(Vec::new, |r| r.records)),
            ("outgoing", outgoing.map_or_else(Vec::new, |r| r.records)),
        ] {
            for fact in facts.into_iter().take(8) {
                if !seen.insert(fact.id.clone()) {
                    continue;
                }
                if verify_candidate.is_none()
                    && fact.kind == FactKind::CallTarget
                    && fact.declaration_resolved
                    && let Some((start, _)) = fact
                        .attributes
                        .source_range
                        .as_ref()
                        .and_then(binding::range)
                    && safe_path(&fact.source)
                {
                    let anchor = Anchor {
                        path: fact.source.clone(),
                        line: start.0,
                        column: start.1,
                        world: fact.owner.world.to_string(),
                        module: String::new(),
                    };
                    verify_candidate = Some(codeana_model::compare::Verification {
                        kind: BindingKind::Call,
                        before: (self.endpoint == Endpoint::Before).then_some(anchor.clone()),
                        after: (self.endpoint == Endpoint::After).then_some(anchor),
                    });
                }
                relations.push(relation(&fact, direction));
            }
        }
        Ok(Some(Observations {
            state: "observed_current",
            relations,
            limited,
            verify_candidate,
        }))
    }

    pub(super) fn verify(&self, anchor: &Anchor, kind: BindingKind) -> Result<Check> {
        let sources = self
            .reader
            .manifest()
            .files
            .iter()
            .filter(|s| {
                s.path == anchor.path
                    && !s.auxiliary
                    && !s.language.is_empty()
                    && (anchor.world.is_empty() || anchor.world == s.world)
                    && (anchor.module.is_empty() || anchor.module == s.module)
            })
            .collect::<Vec<_>>();
        let [source] = sources.as_slice() else {
            let reason = if sources.is_empty() {
                "source_not_in_graph"
            } else {
                "ambiguous_world"
            };
            return Ok(Check::missing(reason, Some(anchor)));
        };
        let filter = FactFilter {
            source: Some(anchor.path.clone()),
            world: Some(source.world.clone()),
            ..Default::default()
        };
        let coverage = self.reader.scan_bounded(
            &FactFilter {
                kinds: vec![FactKind::Coverage],
                ..filter.clone()
            },
            "",
            129,
        )?;
        if !coverage.complete
            || coverage.records.iter().any(|f| {
                f.status != "complete"
                    && binding::binding_coverage(
                        f.attributes
                            .capability
                            .as_ref()
                            .map(String::as_str)
                            .unwrap_or_default(),
                        kind,
                    )
            })
        {
            return Ok(Check::missing("partial_coverage", Some(anchor)));
        }
        let facts = self.reader.scan_bounded(
            &FactFilter {
                kinds: match kind {
                    BindingKind::Call => vec![FactKind::CallSite],
                    BindingKind::Reference => vec![FactKind::Reference],
                },
                ..filter.clone()
            },
            "",
            4097,
        )?;
        if !facts.complete {
            return Ok(Check::missing("occurrence_limit", Some(anchor)));
        }
        let candidates = facts
            .records
            .iter()
            .filter(|fact| binding::relevant(fact.kind, &fact.relation, kind))
            .filter_map(|fact| {
                Some((
                    binding::range(fact.attributes.source_range.as_ref()?)?,
                    fact,
                ))
            })
            .filter(|(range, _)| binding::contains(*range, anchor.position()))
            .collect::<Vec<_>>();
        let selected = match binding::select(anchor, &candidates) {
            Ok(fact) if fact.declaration_resolved => *fact,
            Ok(_) => return Ok(Check::missing("binding_not_exact", Some(anchor))),
            Err(reason) => return Ok(Check::missing(reason, Some(anchor))),
        };
        let target = match kind {
            BindingKind::Reference => {
                Target::from_parts(selected.target.clone(), selected.target_origin.as_ref())
            }
            BindingKind::Call => {
                let bindings = self.reader.scan_bounded(
                    &FactFilter {
                        kinds: vec![FactKind::CallTarget],
                        parent: Some(selected.id.to_string()),
                        ..filter
                    },
                    "",
                    2,
                )?;
                match bindings.records.as_slice() {
                    [fact] if bindings.complete && fact.declaration_resolved => {
                        Target::from_parts(fact.target.clone(), fact.target_origin.as_ref())
                    }
                    _ => None,
                }
            }
        };
        Ok(match target {
            Some(target) => Check::verified(
                anchor,
                Basis {
                    source: "active_graph",
                    profile: self.reader.revision().profile.clone(),
                    world: source.world.clone(),
                    module: source.module.clone(),
                    revision: Some(self.revision.clone()),
                },
                target,
            ),
            None => Check::missing("target_identity_unverified", Some(anchor)),
        })
    }
}
