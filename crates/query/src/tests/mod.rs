//! Shared in-memory graph fixtures. Each behavior suite owns its expected results.
use super::*;
use codeana_model::{AnnotationReader, DispatchAlgorithm, Endpoint, Field, OverviewReader, Stage};
use codeana_model::{DependencyReader, Manifest, Revision};

mod annotations;
mod dispatch;
mod hierarchy;
mod navigation;
mod pipelines;
mod references;

struct MemoryReader {
    revision: Revision,
    facts: Vec<Fact>,
}
impl SourceContext for MemoryReader {
    fn manifest(&self) -> &Manifest {
        &self.revision.manifest
    }
    fn revision(&self) -> &Revision {
        &self.revision
    }
}
impl GraphAccess for MemoryReader {
    fn scan(
        &self,
        filter: &FactFilter,
        after: &str,
        limit: usize,
    ) -> std::result::Result<Vec<Fact>, DomainError> {
        let mut facts = self.select(filter)?;
        facts.retain(|f| f.id.as_str() > after);
        facts.sort_by(|a, b| a.id.cmp(&b.id));
        facts.truncate(limit);
        Ok(facts)
    }

    fn scan_symbols(
        &self,
        text: &str,
        filter: &FactFilter,
        after: &str,
        limit: usize,
    ) -> std::result::Result<Vec<Fact>, DomainError> {
        let mut facts = self.search_symbols_filtered(text, filter)?;
        facts.retain(|f| f.id.as_str() > after);
        facts.sort_by(|a, b| a.id.cmp(&b.id));
        facts.truncate(limit);
        Ok(facts)
    }

    fn select(&self, filter: &FactFilter) -> std::result::Result<Vec<Fact>, DomainError> {
        Ok(self
            .facts
            .iter()
            .filter(|f| {
                (filter.ids.is_empty() || filter.ids.iter().any(|id| id == f.id.as_str()))
                    && (filter.targets.is_empty() || filter.targets.contains(&f.target))
                    && (filter.declaring_owners.is_empty()
                        || filter.declaring_owners.contains(&f.declaring_owner))
                    && (filter.parents.is_empty() || filter.parents.contains(f.input_id()))
                    && (filter.kinds.is_empty() || filter.kinds.contains(&f.kind))
                    && filter.parent.as_ref().is_none_or(|v| v == f.input_id())
                    && filter.target.as_ref().is_none_or(|v| v == &f.target)
                    && filter.source.as_ref().is_none_or(|v| v == &f.source)
                    && filter.world.as_ref().is_none_or(|v| v == &f.owner.world)
                    && filter.qualified_name.as_ref().is_none_or(|v| v == &f.name)
                    && filter.name.as_ref().is_none_or(|v| v == &f.name)
                    && filter.signature.as_ref().is_none_or(|v| v == &f.signature)
                    && (filter.edge_relations.is_empty()
                        || filter.edge_relations.contains(&f.relation))
                    && filter.relation.as_ref().is_none_or(|v| v == &f.relation)
                    && ((filter.module.is_none() && filter.scope.is_none())
                        || self.manifest().files.iter().any(|unit| {
                            unit.path == f.source
                                && unit.world == f.owner.world
                                && filter.module.as_ref().is_none_or(|v| v == &unit.module)
                                && filter.scope.as_ref().is_none_or(|v| v == &unit.scope)
                        }))
            })
            .cloned()
            .collect())
    }
}
impl AnnotationReader for MemoryReader {}
impl OverviewReader for MemoryReader {}
impl DependencyReader for MemoryReader {}
fn navigation_fixture() -> MemoryReader {
    let units = ["a", "b"].map(|module| SourceUnit {
        path: format!("{module}/Api.java"),
        hash: hash("class Api {}"),
        size: 12,
        module: module.into(),
        world: format!("{module}-main"),
        scope: "MAIN".into(),
        language: "java".into(),
        auxiliary: false,
    });
    let fact = |id: &str, kind: &str, module: usize, parent: &str, target: &str| {
        serde_json::from_value(json!({"id":id,"kind":kind,"attributes":{"language":"java"},"name":id,"signature":id,(match kind {"call_site"=>"caller","call_target"=>"call_site","declaration"=>"lexical_parent","facet"=>"subject",_=>"source_id"}):parent,"target":target,"source":units[module].path,"owner":{"world":units[module].world,"producer":"mock","kind":"source","id":units[module].path},"status":"resolved","evidence_complete":true,"declaration_resolved":true,"span":{"start":0,"end":12}})).unwrap()
    };
    MemoryReader {
        revision: Revision {
            archive: Default::default(),
            unit_ownership: None,
            id: "r".into(),
            target: "t".into(),
            project: "p".into(),
            checkout: "c".into(),
            manifest: Manifest {
                files: units.to_vec(),
            },
            profile: "p".into(),
            producer: "mock".into(),
            created: 0,
        },
        facts: vec![
            fact("caller", "declaration", 0, "", ""),
            fact("callee", "declaration", 1, "", ""),
            fact("end", "declaration", 1, "", ""),
            fact("site1", "call_site", 0, "caller", ""),
            fact("binding1", "call_target", 0, "site1", "callee"),
            fact("site2", "call_site", 1, "callee", ""),
            fact("binding2", "call_target", 1, "site2", "end"),
        ],
    }
}
fn hierarchy_fixture() -> MemoryReader {
    let mut reader = navigation_fixture();
    let template = reader.facts[0].clone();
    reader.facts.clear();
    for (id, kind, modifiers) in [
        ("api", "INTERFACE", vec![]),
        ("abstract", "CLASS", vec!["abstract"]),
        ("concrete", "CLASS", vec![]),
        ("final", "CLASS", vec!["final"]),
        ("unknown", "UNKNOWN", vec![]),
    ] {
        let mut fact = template.clone();
        fact.id = id.into();
        fact.name = id.into();
        fact.signature = id.into();
        fact.attributes = serde_json::from_value(json!({
            "entity_kind":"type", "language":"java","element_kind":kind, "modifiers":modifiers
        }))
        .unwrap();
        if id != "api" {
            fact.source = "b/Api.java".into();
            fact.owner.world = "b-main".into();
        }
        reader.facts.push(fact);
    }
    for (id, child, parent, kind) in [
        ("e1", "abstract", "api", "implements"),
        ("e2", "concrete", "abstract", "extends"),
        ("e3", "final", "concrete", "extends"),
        ("e4", "api", "final", "extends"),
        ("e5", "unknown", "api", "implements"),
    ] {
        let mut fact = reader.facts.iter().find(|f| f.id == child).unwrap().clone();
        fact.id = id.into();
        fact.kind = FactKind::Relation;
        fact.source_id = child.into();
        fact.target = parent.into();
        fact.relation = kind.into();
        reader.facts.push(fact);
    }
    reader
}
