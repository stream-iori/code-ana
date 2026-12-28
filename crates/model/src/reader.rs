//! Narrow read capabilities over a fixed revision; no SQL or process dependencies.
use crate::{
    AnnotationContext, AnnotationMetaEdge, CommentFact, CommentFilter, CommentId, CommentLink,
    CommentOrderKey, DomainError, Fact, FactAttributes, FactFilter, FactKind, FileDependency,
    FileKey, Manifest, OverviewGroup, ResourceBudget, ResourceLimit, Revision, SourcePositions,
    SourceUnit, UnavailableCommentInput, source_metrics,
};
use std::collections::BTreeMap;
pub struct VerifiedSource(Vec<u8>);
impl VerifiedSource {
    pub fn verify(bytes: Vec<u8>, hash: &str, mismatch: DomainError) -> Result<Self, DomainError> {
        if source_metrics::hash(&bytes) != hash {
            return Err(mismatch);
        }
        Ok(Self(bytes))
    }
    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }
}

pub trait SourceContext {
    fn source_positions(
        &self,
        _source: &SourceUnit,
        _text: &str,
    ) -> Result<Option<SourcePositions>, DomainError> {
        Ok(None)
    }
    fn resource_budget(&self) -> Option<&ResourceBudget> {
        None
    }
    fn charge(&self, work: u64, bytes: u64) -> Result<(), DomainError> {
        self.resource_budget()
            .map_or(Ok(()), |b| b.charge(work, bytes))
    }
    fn resource_exhausted(&self) -> bool {
        self.resource_budget()
            .is_some_and(ResourceBudget::exhausted)
    }
    fn manifest(&self) -> &Manifest;
    fn revision(&self) -> &Revision;
}
#[derive(Debug)]
pub struct BoundedRead<T> {
    pub records: Vec<T>,
    pub complete: bool,
    pub resource_limit: Option<ResourceLimit>,
}
pub trait GraphAccess: SourceContext {
    fn entity_names(&self, _ids: &[&str]) -> Result<BTreeMap<String, String>, DomainError> {
        Ok(BTreeMap::new())
    }
    fn reference_width(&self) -> Result<u8, DomainError> {
        Ok(0)
    }
    fn reference_id(&self, prefix: &str) -> Result<String, DomainError> {
        Err(DomainError::new(crate::ErrorCode::SymbolNotFound, prefix))
    }
    fn comment_reader(&self) -> Option<&dyn CommentReader> {
        None
    }
    fn scan_bounded(
        &self,
        filter: &FactFilter,
        after: &str,
        limit: usize,
    ) -> Result<BoundedRead<Fact>, DomainError> {
        let records = self.scan(filter, after, limit)?;
        let resource_limit = self.resource_budget().and_then(|b| b.usage().exhausted);
        let complete = records.len() < limit && resource_limit.is_none();
        Ok(BoundedRead {
            records,
            complete,
            resource_limit,
        })
    }
    /// Visit ordered, bounded batches. Returning false stops before fetching more rows.
    fn visit_symbol_ids(
        &self,
        text: &str,
        filter: &FactFilter,
        emit: &mut dyn FnMut(Vec<String>) -> bool,
    ) -> std::result::Result<(), DomainError> {
        self.visit_symbols(text, filter, &mut |facts| {
            emit(facts.into_iter().map(|f| f.id.to_string()).collect())
        })
    }
    fn visit_symbols(
        &self,
        text: &str,
        filter: &FactFilter,
        emit: &mut dyn FnMut(Vec<Fact>) -> bool,
    ) -> Result<(), DomainError> {
        let mut after = String::new();
        loop {
            let read = self.scan_symbols_bounded(text, filter, &after, 500)?;
            let Some(last) = read.records.last() else {
                return Ok(());
            };
            after = last.id.to_string();
            if !emit(read.records) || read.complete || read.resource_limit.is_some() {
                return Ok(());
            }
        }
    }
    fn scan_symbols_bounded(
        &self,
        text: &str,
        filter: &FactFilter,
        after: &str,
        limit: usize,
    ) -> Result<BoundedRead<Fact>, DomainError> {
        let records = self.scan_symbols(text, filter, after, limit)?;
        let resource_limit = self.resource_budget().and_then(|b| b.usage().exhausted);
        let complete = records.len() < limit && resource_limit.is_none();
        Ok(BoundedRead {
            records,
            complete,
            resource_limit,
        })
    }
    fn scan(
        &self,
        filter: &FactFilter,
        after: &str,
        limit: usize,
    ) -> Result<Vec<Fact>, DomainError>;
    fn scan_symbols(
        &self,
        text: &str,
        filter: &FactFilter,
        after: &str,
        limit: usize,
    ) -> Result<Vec<Fact>, DomainError>;
    fn search_symbols_filtered(
        &self,
        text: &str,
        filter: &FactFilter,
    ) -> Result<Vec<Fact>, DomainError> {
        let mut filter = filter.clone();
        filter.kinds = vec![
            FactKind::Declaration,
            FactKind::ExternalSymbol,
            FactKind::Facet,
        ];
        Ok(self
            .select(&filter)?
            .into_iter()
            .filter(|f| {
                f.is_public_entity() && (f.name.contains(text) || f.signature.contains(text))
            })
            .collect())
    }
    fn search_symbols(&self, text: &str) -> std::result::Result<Vec<Fact>, DomainError> {
        Ok(self
            .select(&FactFilter {
                kinds: vec![FactKind::Declaration, FactKind::ExternalSymbol],
                ..Default::default()
            })?
            .into_iter()
            .filter(|f| f.name.contains(text) || f.signature.contains(text))
            .collect())
    }
    fn select(&self, filter: &FactFilter) -> Result<Vec<Fact>, DomainError>;
}
pub trait AnnotationReader: GraphAccess {
    fn annotation_context(&self, direct: &Fact) -> Result<AnnotationContext, DomainError> {
        Ok(AnnotationContext {
            unit: None,
            world: direct.owner.world.clone(),
            producer: direct.owner.producer.clone(),
        })
    }
    fn annotation_meta_edges(
        &self,
        names: &[String],
        direct: &Fact,
    ) -> Result<Vec<AnnotationMetaEdge>, DomainError> {
        if names.is_empty() || names.len() > 500 {
            return Err("ANNOTATION_META_KEY_BUDGET".into());
        }
        let mut pairs = BTreeMap::<(String, String), FactAttributes>::new();
        for fact in self.select(&FactFilter {
            kinds: vec![FactKind::Facet],
            relation: Some("java.annotation.meta".into()),
            ..Default::default()
        })? {
            let (Some(annotation), Some(meta)) = (
                fact.attributes.annotation.as_ref(),
                fact.attributes.meta_annotation.as_ref(),
            ) else {
                continue;
            };
            if fact.owner.world == direct.owner.world
                && fact.owner.producer == direct.owner.producer
                && names.iter().any(|name| name == annotation)
            {
                pairs
                    .entry((annotation.clone(), meta.clone()))
                    .or_default()
                    .merge_min_annotation_meta(&fact.attributes);
            }
        }
        if pairs.len() > 10000 {
            return Err("QUERY_WORK_BUDGET".into());
        }
        Ok(pairs
            .into_iter()
            .map(
                |((annotation, meta_annotation), attributes)| AnnotationMetaEdge {
                    annotation,
                    meta_annotation,
                    attributes,
                },
            )
            .collect())
    }
}
pub trait OverviewReader: GraphAccess {
    fn overview_groups(
        &self,
        _filter: &FactFilter,
        _section: &str,
        _direction: &str,
        _relations: &[String],
    ) -> Result<Vec<OverviewGroup>, DomainError> {
        Err("OVERVIEW_PROJECTION_UNAVAILABLE".into())
    }
    fn count_by_kind(&self, filter: &FactFilter) -> Result<BTreeMap<String, u64>, DomainError> {
        let mut counts = BTreeMap::new();
        for fact in self.select(filter)? {
            *counts.entry(fact.kind.name().into()).or_default() += 1;
        }
        Ok(counts)
    }
}
pub trait DependencyReader: GraphAccess {
    fn reverse_file_dependencies(
        &self,
        _targets: &[FileKey],
        _source_world: Option<&str>,
        _after: &str,
        _limit: usize,
    ) -> Result<Vec<FileDependency>, DomainError> {
        Err("FILE_DEPENDENCIES_UNAVAILABLE".into())
    }
    fn reverse_dependencies(
        &self,
        targets: &[String],
        filter: &FactFilter,
        after: &str,
        limit: usize,
    ) -> Result<Vec<Fact>, DomainError> {
        if targets.len() > 500 || !(1..=1024).contains(&limit) {
            return Err("INVALID_DEPENDENCY_BATCH".into());
        }
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        if !filter.targets.is_empty() || filter.target.is_some() {
            return Err("DEPENDENCY_TARGETS_ALREADY_FILTERED".into());
        }
        let mut filter = filter.clone();
        filter.targets = targets.to_vec();
        if filter.kinds.is_empty() {
            filter.kinds = vec![
                FactKind::Dependency,
                FactKind::Reference,
                FactKind::Relation,
                FactKind::CallTarget,
            ];
        }
        self.scan(&filter, after, limit)
    }
    fn unresolved_consumers(
        &self,
        syntax_targets: &[String],
        filter: &FactFilter,
        after: &str,
        limit: usize,
    ) -> Result<Vec<Fact>, DomainError> {
        if syntax_targets.len() > 500 || !(1..=1024).contains(&limit) {
            return Err("INVALID_DEPENDENCY_BATCH".into());
        }
        if syntax_targets.is_empty() {
            return Ok(Vec::new());
        }
        let mut filter = filter.clone();
        filter.kinds = vec![FactKind::CallSite];
        let mut facts = self.select(&filter)?;
        facts.retain(|fact| {
            fact.id.as_str() > after
                && fact.status == "unresolved"
                && syntax_targets.contains(&fact.name)
        });
        facts.sort_by(|a, b| a.id.cmp(&b.id));
        facts.truncate(limit);
        Ok(facts)
    }
}
/// Composite capability used only by the query dispatcher.
pub trait GraphReader:
    GraphAccess + AnnotationQueryReader + OverviewReader + DependencyReader
{
}
impl<T: GraphAccess + AnnotationReader + OverviewReader + DependencyReader + ?Sized> GraphReader
    for T
{
}
pub trait AnnotationQueryReader: GraphAccess + AnnotationReader {}
impl<T: GraphAccess + AnnotationReader + ?Sized> AnnotationQueryReader for T {}

/// Budget attachment for FILES operations, without granting semantic graph capabilities.
pub struct BudgetedSource<'a> {
    pub inner: &'a dyn SourceContext,
    pub budget: &'a ResourceBudget,
}
impl SourceContext for BudgetedSource<'_> {
    fn manifest(&self) -> &Manifest {
        self.inner.manifest()
    }
    fn revision(&self) -> &Revision {
        self.inner.revision()
    }
    fn resource_budget(&self) -> Option<&ResourceBudget> {
        Some(self.budget)
    }
}

/// Comment algorithms consume a fixed revision through this port, never a Store or Engine.
/// Implementors must use the SourceContext budget for candidate enumeration and link copies.
pub trait CommentReader: SourceContext {
    /// Read frozen input availability, never current workspace configuration.
    fn unavailable_comment_inputs(&self) -> Result<Vec<UnavailableCommentInput>, DomainError> {
        Ok(Vec::new())
    }
    fn scan_comments(
        &self,
        terms: &[String],
        filter: &CommentFilter,
        after: Option<&CommentOrderKey>,
        limit: usize,
    ) -> Result<BoundedRead<CommentFact>, DomainError>;
    fn comment_links(&self, ids: &[CommentId]) -> Result<Vec<CommentLink>, DomainError>;
}
