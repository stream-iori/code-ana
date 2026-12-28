//! Query semantics operate on a fixed read port, independent of SQLite and RPC.
pub mod input_contract;
use anyhow::{Result, bail, ensure};
mod annotations;
mod calls;
mod command;
pub use command::CompiledQuery;
use command::{
    CompiledStage, DispatchOptions, GraphOperation, Hierarchy, Occurrence, OverviewOptions,
    QueryExecution, RuntimeOptions, Selection, SourceOptions, TextPattern, Traversal,
};
mod comments;
mod dispatch;
mod hierarchy;
mod java_dispatch;
mod java_policy;
mod language_policy;
mod navigation;
mod overview;
mod pipeline;
pub use pipeline::{PipelineStageIndex, stage_handoff};
mod source;
mod text;
use codeana_model::OperationArgs;
use codeana_model::{
    CallSiteLocation, DomainError, ErrorCode, Evidence, ExternalTargetEvidence, Fact, FactFilter,
    FactKind, GraphAccess, GraphReader, Instantiability, MAX_FACTS, Operation, Output,
    QueryPageLimits, Record, ResourceBudget, SearchIn, SourceContext, SourceUnit, VisibilityFilter,
    hash,
};
fn work_limit(r: &dyn SourceContext) -> usize {
    r.resource_budget().map_or(100_000, |b| {
        usize::try_from(b.usage().limits.max_work).unwrap_or(usize::MAX)
    })
}

#[cfg(test)]
use serde_json::json;
pub use source::{SourceLocation, SourceReader, worktree_snippets};
use std::collections::{BTreeMap, BTreeSet};
use text::text_matcher;
fn select(r: &dyn GraphAccess, f: FactFilter) -> Result<Vec<Fact>> {
    r.select(&f).map_err(anyhow::Error::new)
}
pub const OPERATIONS: &[&str] = &[
    "resolve",
    "search-code",
    "search-comments",
    "structure",
    "calls",
    "call-sites",
    "references",
    "source",
    "annotations",
    "type-relations",
    "callable-relations",
    "runtime-implementations",
    "dispatch",
    "trace",
    "overview",
    "search-text",
    "pipeline",
];
fn overview_relations(value: &str) -> Result<Vec<String>> {
    if value.is_empty() {
        return Ok(Vec::new());
    }
    let mut selected = BTreeSet::new();
    for item in value.split(',').map(str::trim) {
        use codeana_model::relations;
        let relations: &[&str] = match item {
            "type" => relations::TYPES,
            "reads" | "READS" => relations::READS,
            "writes" | "WRITES" => relations::WRITES,
            "config" => relations::CONFIG,
            "all" => {
                selected.extend(
                    relations::GROUPS
                        .iter()
                        .flat_map(|g| g.iter().copied())
                        .map(str::to_owned),
                );
                continue;
            }
            "calls" | "CALLS" => &["calls"],
            "INHERITS" | "extends" => &["extends"],
            "IMPLEMENTS" | "implements" => &["implements"],
            "injects" | "INJECTS" => &["injects_possible"],
            "WIRES" => &["wires_possible"],
            "handles_possible" => &["handles"],
            "BINDS_TO" => &["binds_to", "config_member"],
            _ => {
                let name = item.to_ascii_lowercase();
                ensure!(
                    relations::GROUPS
                        .iter()
                        .any(|group| group.contains(&name.as_str())),
                    DomainError::new(ErrorCode::OverviewRelationInvalid, item.to_owned())
                );
                selected.insert(name);
                continue;
            }
        };
        selected.extend(relations.iter().map(|relation| (*relation).to_owned()));
    }
    Ok(selected.into_iter().collect())
}
fn reference_relations(value: &str) -> Result<Vec<String>> {
    let invalid = || {
        DomainError::new(
            ErrorCode::ReferenceRelationInvalid,
            format!(
                "--relation {value:?} expects {}. Use calls for invocations or type-relations for inheritance",
                input_contract::REFERENCE_RELATIONS
            ),
        )
    };
    let relations =
        overview_relations(if value.is_empty() { "all" } else { value }).map_err(|_| invalid())?;
    ensure!(
        relations
            .iter()
            .all(|r| !matches!(r.as_str(), "calls" | "extends" | "implements")),
        invalid()
    );
    Ok(relations)
}

fn hierarchy_options(
    operation: Operation,
    instantiability: Instantiability,
    transitive: bool,
) -> Result<()> {
    ensure!(
        instantiability == Instantiability::Default
            || operation == Operation::RuntimeImplementations,
        DomainError::new(ErrorCode::InstantiabilityRequiresRuntimeImplementations, "")
    );
    ensure!(
        !transitive
            || matches!(
                operation,
                Operation::TypeRelations | Operation::CallableRelations
            ),
        DomainError::new(ErrorCode::TransitiveRequiresHierarchyRelations, "")
    );
    Ok(())
}
#[derive(Clone)]
struct Filters {
    visibility: Option<VisibilityFilter>,
    paths: Option<std::sync::Arc<globset::GlobSet>>,
}

fn preflight_query(request: &OperationArgs, common: Option<&Filters>) -> Result<Filters> {
    ensure!(
        request.scope.is_empty() || input_contract::QUERY_SCOPES.contains(&request.scope.as_str()),
        DomainError::new(
            ErrorCode::InvalidArgument,
            format!(
                "--scope {:?} expects {}",
                request.scope,
                input_contract::QUERY_SCOPES.join(", ")
            )
        )
    );
    ensure!(
        request.search_in == SearchIn::Names
            || request.operation == Operation::SearchCode
            || request.operation == Operation::Pipeline,
        DomainError::new(ErrorCode::CommentSearchIn, "requires search-code")
    );
    dispatch::options(request.operation, request.algorithm, request.analysis_world)?;
    hierarchy_options(
        request.operation,
        request.instantiability,
        request.transitive,
    )?;
    ensure!(
        !request.meta || request.operation == codeana_model::Operation::Annotations,
        codeana_model::DomainError::new(codeana_model::ErrorCode::MetaRequiresAnnotations, "")
    );
    if request.operation == codeana_model::Operation::References && !request.relation.is_empty() {
        reference_relations(&request.relation)?;
    }
    if request.operation == codeana_model::Operation::Overview
        && request.overview_section == "dependencies"
    {
        overview_relations(&request.relation)?;
    }
    if !request.overview_section.is_empty() || request.overview_depth > 0 {
        ensure!(
            request.operation == codeana_model::Operation::Overview,
            codeana_model::DomainError::new(codeana_model::ErrorCode::OverviewSectionOperation, "")
        );
        ensure!(
            matches!(
                request.overview_section.as_str(),
                "" | "project" | "modules" | "packages" | "dependencies"
            ),
            codeana_model::DomainError::new(codeana_model::ErrorCode::OverviewSectionInvalid, "")
        );
        ensure!(
            request.overview_depth <= 128,
            codeana_model::DomainError::new(codeana_model::ErrorCode::OverviewDepthBudget, "")
        );
    }
    ensure!(
        request.text_context <= 100,
        codeana_model::DomainError::new(
            codeana_model::ErrorCode::TextContextBudget,
            "maximum 100".to_string()
        )
    );
    if request.text_regex || request.text_ignore_case || request.text_context > 0 {
        ensure!(
            request.operation == codeana_model::Operation::SearchText
                || (request.operation == codeana_model::Operation::Pipeline
                    && request
                        .stages
                        .first()
                        .is_some_and(|s| s.operation == codeana_model::Operation::SearchText)),
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::TextOptionsRequireSearchText,
                ""
            )
        );
    }
    if request.operation == Operation::SearchComments {
        codeana_comment_search::validate_query(&request.selector)?;
    }
    if request.operation == Operation::SearchCode {
        validate_code_search(&request.selector, request)?;
    }
    ensure!(
        request.package.is_empty() || request.package_prefix.is_empty(),
        codeana_model::DomainError::new(codeana_model::ErrorCode::PackageFilterConflict, "")
    );
    ensure!(
        request.paths.len() <= 64,
        codeana_model::DomainError::new(codeana_model::ErrorCode::PathFilterBudget, "")
    );
    let filters = if let Some(filters) = common {
        filters.clone()
    } else {
        let mut paths = globset::GlobSetBuilder::new();
        for path in &request.paths {
            ensure!(
                !path.starts_with('/')
                    && !path.contains('\\')
                    && path.split('/').all(|part| !matches!(part, "" | "." | "..")),
                codeana_model::DomainError::new(codeana_model::ErrorCode::InvalidPathFilter, "")
            );
            paths.add(
                globset::GlobBuilder::new(path)
                    .literal_separator(true)
                    .backslash_escape(false)
                    .build()?,
            );
        }
        Filters {
            visibility: VisibilityFilter::parse(&request.visibility)?,
            paths: if request.paths.is_empty() {
                None
            } else {
                Some(std::sync::Arc::new(paths.build()?))
            },
        }
    };
    ensure!(
        request.depth <= 32,
        codeana_model::DomainError::new(
            codeana_model::ErrorCode::DepthBudget,
            "maximum 32".to_string()
        )
    );
    QueryPageLimits::from(request).records()?;
    ensure!(
        request.stages.len() <= 16,
        codeana_model::DomainError::new(codeana_model::ErrorCode::PipelineStageBudget, "")
    );
    ensure!(
        request.direction.is_empty()
            || matches!(request.direction.as_str(), "in" | "out")
            || (request.operation == codeana_model::Operation::Overview
                && request.direction == codeana_model::Direction::Both),
        codeana_model::DomainError::new(codeana_model::ErrorCode::InvalidDirection, "")
    );
    if request.operation == Operation::Pipeline {
        pipeline::preflight(request)?;
    }
    Ok(filters)
}

fn validate_code_search(pattern: &str, request: &OperationArgs) -> Result<()> {
    if request.search_in != SearchIn::Names {
        return Ok(codeana_comment_search::validate_query(pattern)?);
    }
    let has_filter = !request.paths.is_empty()
        || request.synthetic.is_some()
        || (!request.scope.is_empty() && request.scope != "ALL")
        || [
            &request.signature,
            &request.package,
            &request.package_prefix,
            &request.entity_kind,
            &request.annotation,
            &request.visibility,
            &request.module,
            &request.world,
        ]
        .iter()
        .any(|value| !value.trim().is_empty());
    ensure!(
        !pattern.trim().is_empty() || has_filter,
        DomainError::new(
            ErrorCode::SelectorRequired,
            "search-code requires a pattern or a declaration filter such as --path"
        )
    );
    Ok(())
}
pub fn resolve(r: &dyn GraphAccess, selector: &str, unique: bool) -> Result<Vec<Fact>> {
    ensure!(
        !selector.is_empty(),
        codeana_model::DomainError::new(codeana_model::ErrorCode::SelectorRequired, "")
    );
    let expanded = navigation_id(r, selector)?;
    let selector = expanded.as_str();
    let exact = select(
        r,
        FactFilter {
            ids: vec![selector.into()],
            ..Default::default()
        },
    )?;
    let facts = if exact.is_empty() {
        select(
            r,
            FactFilter {
                kinds: vec![
                    FactKind::Declaration,
                    FactKind::ExternalSymbol,
                    FactKind::Facet,
                ],
                name: Some(selector.into()),
                ..Default::default()
            },
        )?
        .into_iter()
        .filter(Fact::is_public_entity)
        .collect()
    } else {
        exact
    };
    if r.resource_exhausted() {
        return Err(ResourceBudget::error().into());
    }
    if facts.is_empty() {
        require_available_inputs(r, &Selection::default(), selector)?;
    }
    ensure!(
        !facts.is_empty(),
        codeana_model::DomainError::new(
            codeana_model::ErrorCode::SymbolNotFound,
            selector.to_string()
        )
    );
    ensure!(
        !unique || facts.len() == 1,
        codeana_model::DomainError::new(
            codeana_model::ErrorCode::AmbiguousSelector,
            selector.to_string()
        )
    );
    Ok(facts)
}
fn scope_filter(req: &Selection) -> FactFilter {
    FactFilter {
        world: (!req.world.is_empty()).then(|| req.world.clone()),
        module: (!req.module.is_empty()).then(|| req.module.clone()),
        scope: (!req.scope.is_empty() && req.scope != "ALL").then(|| req.scope.clone()),
        ..Default::default()
    }
}
fn selector_filter(r: &dyn GraphAccess, req: &Selection) -> Result<FactFilter> {
    let mut filter = scope_filter(req);
    filter.name = (!req.name.is_empty()).then(|| req.name.clone());
    filter.signature = (!req.signature.is_empty()).then(|| req.signature.clone());
    filter.package = (!req.package.is_empty()).then(|| req.package.clone());
    filter.package_prefix = (!req.package_prefix.is_empty()).then(|| req.package_prefix.clone());
    filter.entity_kind = (!req.entity_kind.is_empty()).then(|| req.entity_kind.clone());
    filter.annotation = (!req.annotation.is_empty()).then(|| req.annotation.clone());
    filter.visibility = req.visibility;
    filter.synthetic = req.synthetic;
    if let Some(patterns) = &req.paths {
        let mut sources = BTreeSet::new();
        for source in &r.manifest().files {
            r.charge(1, 0)?;
            if patterns.is_match(&source.path) {
                r.charge(1, source.path.len() as u64)?;
                sources.insert(source.path.clone());
            }
        }
        filter.sources = sources.into_iter().collect();
        if filter.sources.is_empty() {
            filter.source = Some("\0no-captured-source".into());
        }
    }
    Ok(filter)
}
fn position_candidates(
    r: &dyn GraphAccess,
    filter: &FactFilter,
    selector: &str,
) -> Result<Option<Vec<Fact>>> {
    let Some((path, tail)) = selector.rsplit_once(':') else {
        return Ok(None);
    };
    let Ok(n) = tail.parse::<i64>() else {
        return Ok(None);
    };
    let (path, line, column) = match path.rsplit_once(':') {
        Some((path, l)) if l.parse::<i64>().is_ok() => (path, l.parse::<i64>()?, Some(n)),
        _ => (path, n, None),
    };
    if !r.manifest().files.iter().any(|f| f.path == path) {
        return Ok(None);
    }
    let mut f = filter.clone();
    f.ids.clear();
    f.kinds = vec![FactKind::Declaration];
    f.source = Some(path.into());
    let mut found = vec![];
    for fact in select(r, f)? {
        let a = &fact.attributes;
        let Some(range) = a
            .region_range
            .as_ref()
            .or(a.declaration_range.as_ref())
            .or(a.source_range.as_ref())
        else {
            continue;
        };
        let (Some(l), Some(c), Some(e), Some(d)) = (
            range.begin_line,
            range.begin_column,
            range.end_line,
            range.end_column,
        ) else {
            continue;
        };
        let start = (l, c);
        let end = (e, d);
        if column.map_or(line >= l && (line < e || line == e && d > 1), |col| {
            col > 0 && start <= (line, col) && (line, col) < end
        }) {
            found.push((start, end, fact));
        }
    }
    if column.is_some() {
        found.sort_by_key(|(start, end, _)| (std::cmp::Reverse(*start), *end));
        if let Some((s, e, _)) = found.first() {
            let best = (*s, *e);
            found.retain(|(s, e, _)| (*s, *e) == best);
        }
    }
    Ok(Some(found.into_iter().map(|(_, _, f)| f).collect()))
}

fn navigation_id(r: &dyn GraphAccess, selector: &str) -> Result<String> {
    if let Some(hex) = selector.strip_prefix('@')
        && (8..=64).contains(&hex.len())
        && hex
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Ok(r.reference_id(hex)?);
    }
    Ok(selector.to_string())
}

fn resolve_scoped(
    r: &dyn GraphAccess,
    req: &Selection,
    list_candidates: bool,
) -> Result<Vec<Fact>> {
    ensure!(
        !req.selector.is_empty() || !req.signature.is_empty(),
        codeana_model::DomainError::new(codeana_model::ErrorCode::SelectorRequired, "")
    );
    let selector = if req.selector.is_empty() {
        &req.signature
    } else {
        &req.selector
    };
    let expanded = navigation_id(r, selector)?;
    let selector = &expanded;
    let mut filter = selector_filter(r, req)?;
    filter.ids = vec![selector.clone()];
    let mut facts = select(r, filter.clone())?;
    let public_id = [
        "call-site:",
        "call-target:",
        "edge:",
        "annotation:",
        "external:",
        "diagnostic:",
        "coverage:",
        "java-core::java::",
    ]
    .iter()
    .any(|prefix| selector.starts_with(prefix))
        || selector.rsplit_once('_').is_some_and(|(_, digest)| {
            digest.len() == 64 && digest.bytes().all(|c| c.is_ascii_hexdigit())
        });
    let positioned = if facts.is_empty() && !public_id {
        position_candidates(r, &filter, selector)?
    } else {
        None
    };
    if let Some(candidates) = positioned {
        facts = candidates;
    } else if facts.is_empty() && !public_id {
        filter.ids.clear();
        filter.kinds = vec![
            FactKind::Declaration,
            FactKind::ExternalSymbol,
            FactKind::Facet,
        ];
        filter.signature = Some(selector.clone());
        facts = select(r, filter.clone())?
            .into_iter()
            .filter(Fact::is_public_entity)
            .collect();
        if facts.is_empty() && selector.contains('.') {
            let mut qualified = filter.clone();
            qualified.signature = None;
            qualified.kinds = vec![FactKind::Declaration];
            qualified.qualified_name = Some(selector.clone());
            facts = select(r, qualified)?;
        }
        if facts.is_empty() {
            filter.signature = (!req.signature.is_empty()).then(|| req.signature.clone());
            filter.name = Some(selector.clone());
            facts = select(r, filter)?
                .into_iter()
                .filter(Fact::is_public_entity)
                .collect();
        }
    }
    if r.resource_exhausted() {
        return Err(ResourceBudget::error().into());
    }
    if facts.is_empty() {
        require_available_inputs(r, req, selector)?;
    }
    ensure!(
        !facts.is_empty(),
        codeana_model::DomainError::new(
            codeana_model::ErrorCode::SymbolNotFound,
            req.selector.to_string()
        )
    );
    let internal = facts
        .iter()
        .any(|fact| fact.is_public_entity() && fact.kind != FactKind::ExternalSymbol);
    if internal {
        facts.retain(|fact| fact.kind != FactKind::ExternalSymbol);
    }
    if req.unique && facts.len() != 1 {
        let detail = if list_candidates {
            let ids: BTreeSet<_> = facts.iter().map(|fact| fact.id.as_str()).collect();
            let candidates = ids.into_iter().take(3).collect::<Vec<_>>().join(", ");
            format!("{selector}. Candidate IDs: {candidates}. Omit --unique to list matches.")
        } else {
            selector.to_owned()
        };
        bail!(DomainError::new(ErrorCode::AmbiguousSelector, detail));
    }
    Ok(facts)
}
fn selection_evidence(r: &dyn SourceContext, req: &Selection) -> Evidence {
    let mut e = Evidence::complete();
    if r.charge(r.manifest().files.len() as u64, 0).is_err() {
        return e;
    }
    if (!req.scope.is_empty()
        && req.scope != "ALL"
        && !r.manifest().files.iter().any(|s| s.scope == req.scope))
        || (!req.world.is_empty() && !r.manifest().files.iter().any(|s| s.world == req.world))
        || (!req.module.is_empty() && !r.manifest().files.iter().any(|s| s.module == req.module))
    {
        e.semantic = false;
        e.enumeration = false;
        e.reasons.push("selection_not_captured".into());
    }

    e
}
fn require_available_inputs(r: &dyn GraphAccess, req: &Selection, selector: &str) -> Result<()> {
    let mut filter = scope_filter(req);
    filter.kinds = vec![FactKind::Coverage];
    filter.incomplete_coverage_only = true;
    let unavailable = select(r, filter)?
        .iter()
        .any(|f| f.owner.producer == "codeana-inputs" && f.status != "complete");
    ensure!(
        !unavailable,
        codeana_model::DomainError::new(
            codeana_model::ErrorCode::SemanticInputsUnavailable,
            format!(
                "{selector}: selected inputs lack semantic context; inspect report/doctor and preparation logs"
            )
        )
    );
    Ok(())
}
fn coverage(r: &dyn GraphAccess, req: &Selection, all_scopes: bool) -> Result<Evidence> {
    let mut e = selection_evidence(r, req);
    let mut filter = scope_filter(req);
    filter.kinds = vec![FactKind::Coverage];
    filter.incomplete_coverage_only = true;
    // Incoming callers can originate in any captured module. Their coverage matters too.
    if all_scopes {
        filter.module = None;
        filter.scope = None;
        filter.world = None;
    }
    let cov = select(r, filter)?;
    for c in cov {
        if !c.evidence_complete || c.status != "complete" {
            e.semantic = false;
            e.reasons
                .push(format!("coverage:{}:{}", c.source, c.status));
        }
    }
    Ok(e)
}
fn allowed(r: &dyn GraphAccess, req: &Selection, f: &Fact) -> bool {
    if !req.world.is_empty() && f.owner.world != req.world {
        return false;
    }
    if req.module.is_empty() && (req.scope.is_empty() || req.scope == "ALL") {
        return true;
    }
    if r.charge(r.manifest().files.len() as u64, 0).is_err() {
        return false;
    }
    r.manifest().files.iter().any(|s| {
        s.path == f.source
            && (req.module.is_empty() || s.module == req.module)
            && (req.scope.is_empty() || req.scope == "ALL" || s.scope == req.scope)
    })
}
fn values(facts: impl IntoIterator<Item = Fact>) -> Vec<Record> {
    facts.into_iter().map(Record::from).collect()
}
#[derive(Default)]
struct CallLinks {
    locations: Vec<CallSiteLocation>,
    sites: Vec<String>,
    external: BTreeSet<ExternalTargetEvidence>,
}

impl CallLinks {
    fn add(&mut self, site: &Fact, target: &Fact) {
        self.sites.push(site.id.to_string());
        self.locations.push(CallSiteLocation {
            id: site.id.to_string(),
            path: site.source.clone(),
            range: site.attributes.source_range.as_ref().cloned(),
        });
        if target.target.starts_with("external:") {
            self.external.insert(target.external_target_evidence());
        }
    }
}

fn call_edges_many(
    r: &dyn GraphAccess,
    ids: &[String],
    incoming: bool,
    evidence: &mut Evidence,
) -> Result<BTreeMap<(String, String), CallLinks>> {
    let mut edges = BTreeMap::<(String, String), CallLinks>::new();
    if incoming {
        let targets = select(
            r,
            FactFilter {
                kinds: vec![FactKind::CallTarget],
                targets: ids.to_vec(),
                ..Default::default()
            },
        )?;
        for chunk in targets.chunks(500) {
            let sites = select(
                r,
                FactFilter {
                    kinds: vec![FactKind::CallSite],
                    ids: chunk.iter().map(|t| t.call_site.clone()).collect(),
                    ..Default::default()
                },
            )?;
            let by_id: BTreeMap<_, _> = sites.into_iter().map(|s| (s.id.to_string(), s)).collect();
            for t in chunk {
                if t.status != "resolved" || !t.declaration_resolved {
                    evidence.semantic = false;
                    evidence
                        .reasons
                        .push(format!("unresolved_binding:{}", t.id));
                    continue;
                }
                if !t.evidence_complete {
                    evidence.semantic = false;
                    evidence.reasons.push(format!("binding:{}", t.id));
                }
                if let Some(s) = by_id.get(&t.call_site) {
                    edges
                        .entry((s.caller.clone(), t.target.clone()))
                        .or_default()
                        .add(s, t);
                } else {
                    evidence.semantic = false;
                    evidence
                        .reasons
                        .push(format!("missing_call_site:{}", t.call_site));
                }
            }
        }
    } else {
        let sites = select(
            r,
            FactFilter {
                kinds: vec![FactKind::CallSite],
                parents: ids.to_vec(),
                ..Default::default()
            },
        )?;
        for chunk in sites.chunks(500) {
            let by_id: BTreeMap<_, _> = chunk.iter().map(|s| (s.id.as_str(), s)).collect();
            let mut resolved_sites = BTreeSet::new();
            let targets = select(
                r,
                FactFilter {
                    kinds: vec![FactKind::CallTarget],
                    parents: chunk.iter().map(|s| s.id.to_string()).collect(),
                    ..Default::default()
                },
            )?;
            for t in targets {
                if t.status != "resolved" || !t.declaration_resolved {
                    evidence.semantic = false;
                    evidence
                        .reasons
                        .push(format!("unresolved_binding:{}", t.id));
                    continue;
                }
                if !t.evidence_complete {
                    evidence.semantic = false;
                    evidence.reasons.push(format!("binding:{}", t.id));
                }
                if let Some(s) = by_id.get(t.call_site.as_str()) {
                    resolved_sites.insert(s.id.as_str());
                    edges
                        .entry((s.caller.clone(), t.target.clone()))
                        .or_default()
                        .add(s, &t);
                }
            }
            for site in chunk {
                if !resolved_sites.contains(site.id.as_str()) {
                    evidence.semantic = false;
                    evidence
                        .reasons
                        .push(format!("missing_resolved_target:{}", site.id));
                }
            }
        }
    }
    Ok(edges)
}
/// Freeze a search in bounded batches; IDs are the stable, unique sort key.
fn stream_search_query(
    r: &dyn GraphReader,
    req: &Selection,
    sink: &mut dyn FnMut(Vec<Record>) -> Result<()>,
) -> Result<Output> {
    let evidence = coverage(r, req, false)?;
    let filter = selector_filter(r, req)?;
    let mut after = String::new();
    let width = r.reference_width()?;
    let mut delivery = Ok(());
    r.visit_symbols(&req.selector, &filter, &mut |batch| {
        delivery = (|| {
            ensure!(
                batch.len() <= 512,
                codeana_model::DomainError::new(
                    codeana_model::ErrorCode::InvalidScanBatchResult,
                    ""
                )
            );
            if batch.is_empty() {
                return Ok(());
            }
            for fact in &batch {
                ensure!(
                    fact.id > after,
                    codeana_model::DomainError::new(
                        codeana_model::ErrorCode::UnorderedScanResult,
                        ""
                    )
                );
                after.clear();
                after.push_str(fact.id.as_str());
            }
            let mut records = values(batch);
            set_width(&mut records, width);
            sink(records)
        })();
        delivery.is_ok()
    })?;
    delivery?;
    Ok(Output {
        delivery: Default::default(),
        revision: r.revision().id.to_string(),
        producer: r.revision().producer.clone(),
        evidence,
        ..Default::default()
    })
}
pub fn resource_output(r: &dyn SourceContext, result: Result<Output>) -> Result<Output> {
    let mut out = match result {
        Ok(out) => out,
        Err(e)
            if e.downcast_ref::<DomainError>()
                .is_some_and(|e| e.code == ErrorCode::ComputationLimit) =>
        {
            Output {
                revision: r.revision().id.to_string(),
                producer: r.revision().producer.clone(),
                evidence: Evidence::complete(),
                ..Default::default()
            }
        }
        Err(e) => return Err(e),
    };
    if let Some(budget) = r.resource_budget() {
        budget.apply(&mut out.evidence);
    }
    Ok(out)
}
fn set_width(records: &mut [Record], width: u8) {
    for row in records {
        match row {
            Record::Fact(f) => f.reference_width = width,
            Record::Call(c) => c.reference_width = width,
            _ => {}
        }
    }
}
impl CompiledQuery {
    fn execute(
        &self,
        reader: &dyn GraphReader,
        mut source: source::SourceSession<'_>,
    ) -> Result<Output> {
        let mut out = resource_output(
            reader,
            run_query_inner(reader, self, &self.selection, &mut source),
        )?;
        if !out.records.is_empty() {
            let width = reader.reference_width()?;
            set_width(&mut out.records, width);
            if width > 0 && !reader.resource_exhausted() {
                let ids = out
                    .records
                    .iter()
                    .filter_map(|row| {
                        if let Record::Call(c) = row {
                            Some([c.from.as_str(), c.to.as_str()])
                        } else {
                            None
                        }
                    })
                    .flatten()
                    .filter(|id| !id.starts_with("external:"))
                    .collect::<std::collections::BTreeSet<_>>();
                if !ids.is_empty() {
                    match reader.entity_names(&ids.into_iter().collect::<Vec<_>>()) {
                        Ok(names) => {
                            for row in &mut out.records {
                                if let Record::Call(call) = row {
                                    call.from_name = names.get(&call.from).cloned();
                                    call.to_name = names.get(&call.to).cloned().or_else(|| {
                                        call.to.strip_prefix("external:").map(str::to_string)
                                    });
                                }
                            }
                        }
                        Err(e) if e.code == ErrorCode::ComputationLimit => {
                            if let Some(budget) = reader.resource_budget() {
                                budget.apply(&mut out.evidence);
                            }
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
            }
        }
        Ok(out)
    }
    pub fn run_verified(
        &self,
        reader: &dyn GraphReader,
        source: SourceReader<'_>,
    ) -> Result<Output> {
        self.execute(
            reader,
            source::SourceSession::new(source::Input::Verified(source)),
        )
    }
    pub fn stream_identities(
        &self,
        reader: &dyn GraphReader,
        sink: &mut dyn FnMut(Vec<String>) -> Result<()>,
    ) -> Result<Output> {
        ensure!(
            matches!(self.action, QueryExecution::SearchCode(_)),
            DomainError::new(ErrorCode::StreamSearchOperationRequired, "")
        );
        resource_output(
            reader,
            (|| {
                let req = &self.selection;
                let evidence = coverage(reader, req, false)?;
                let filter = selector_filter(reader, req)?;
                let mut delivery = Ok(());
                let mut last = String::new();
                reader.visit_symbol_ids(&req.selector, &filter, &mut |ids| {
                    delivery = (|| {
                        ensure!(
                            ids.len() <= 512,
                            DomainError::new(ErrorCode::InvalidScanBatchResult, "")
                        );
                        for id in &ids {
                            ensure!(
                                id > &last,
                                DomainError::new(ErrorCode::UnorderedScanResult, "")
                            );
                            last.clone_from(id);
                        }
                        sink(ids)
                    })();
                    delivery.is_ok()
                })?;
                delivery?;
                Ok(Output {
                    revision: reader.revision().id.to_string(),
                    producer: reader.revision().producer.clone(),
                    evidence,
                    ..Default::default()
                })
            })(),
        )
    }

    pub fn stream_search(
        &self,
        reader: &dyn GraphReader,
        sink: &mut dyn FnMut(Vec<Record>) -> Result<()>,
    ) -> Result<Output> {
        ensure!(
            matches!(self.action, QueryExecution::SearchCode(_)),
            DomainError::new(ErrorCode::StreamSearchOperationRequired, "")
        );
        resource_output(reader, stream_search_query(reader, &self.selection, sink))
    }
}

fn run_query_inner(
    r: &dyn GraphReader,
    plan: &CompiledQuery,
    selection: &Selection,
    source: &mut source::SourceSession<'_>,
) -> Result<Output> {
    let input = source.input;
    let read_source = &|unit: &SourceUnit| input.bytes(plan.source.mode, unit);
    let graph = match &plan.action {
        QueryExecution::SearchText(pattern) => {
            let mut records = Vec::new();
            let mut output = text::scan(r, selection, pattern, read_source, None, &mut |batch| {
                ensure!(
                    records.len() + batch.len() <= MAX_FACTS,
                    DomainError::new(ErrorCode::TextWorkBudget, "")
                );
                records.extend(batch);
                Ok(())
            })?;
            output.records = records;
            return Ok(output);
        }
        QueryExecution::SearchComments => return comments::run(r, selection, read_source),
        QueryExecution::SearchCode(search_in) if *search_in != SearchIn::Names => {
            return comments::search_code(r, selection, *search_in, read_source);
        }
        QueryExecution::SearchCode(_) => {
            let mut records = Vec::new();
            let mut output = stream_search_query(r, selection, &mut |batch| {
                records.extend(batch);
                Ok(())
            })?;
            output.records = records;
            return Ok(output);
        }
        QueryExecution::Graph(graph) => graph,
    };
    let mut evidence = coverage(r, selection, plan.all_coverage)?;
    let mut records = match graph {
        GraphOperation::Resolve => navigation::resolve(r, selection, &mut evidence)?,
        GraphOperation::Overview(options) => overview::run(r, selection, options, &mut evidence)?,
        GraphOperation::Source => source::run(r, selection, plan.source, source)?,
        GraphOperation::Structure(depth) => {
            navigation::structure(r, selection, *depth, &mut evidence)?
        }
        GraphOperation::Occurrences(kind) => {
            navigation::occurrences(r, selection, kind, &mut evidence)?
        }
        GraphOperation::Trace { traversal, target } => {
            calls::trace(r, selection, *traversal, target, &mut evidence)?
        }
        GraphOperation::Calls(traversal) => calls::run(r, selection, *traversal, &mut evidence)?,
        GraphOperation::Runtime(options) => hierarchy::runtime(
            r,
            options,
            resolve_scoped(r, selection, false)?,
            &mut evidence,
        )?,
        GraphOperation::Relations(options) => hierarchy::relations(
            r,
            selection,
            options,
            resolve_scoped(r, selection, false)?,
            &mut evidence,
        )?,
        GraphOperation::Dispatch(options) => dispatch::run(r, selection, options, &mut evidence)?,
        GraphOperation::Pipeline(stages) => pipeline::run(r, stages, source, &mut evidence)?,
    };
    calls::bindings(r, &mut records)?;
    records.sort_by(Record::query_cmp);
    if records.len() > 10000 {
        records.truncate(10000);
        evidence.enumeration = false;
        evidence.limits.push("records".into());
    }
    evidence.limits.sort();
    evidence.limits.dedup();
    evidence.reasons.sort();
    evidence.reasons.dedup();
    Ok(Output {
        delivery: Default::default(),
        revision: r.revision().id.to_string(),
        producer: r.revision().producer.clone(),
        records,
        evidence,
        cursor: String::new(),
    })
}

/// Transport DTOs and typed domain requests share the same checked query entry.
pub fn preflight<'a, R>(request: &'a R) -> Result<()>
where
    OperationArgs: From<&'a R>,
{
    let request = OperationArgs::from(request);
    if OPERATIONS.contains(&request.operation.as_str()) {
        CompiledQuery::compile(request).map(drop)
    } else {
        preflight_query(&request, None).map(drop)
    }
}
pub fn run<'a, R>(
    reader: &dyn GraphReader,
    request: &'a R,
    source: &dyn Fn(&SourceUnit) -> Result<Vec<u8>>,
) -> Result<Output>
where
    OperationArgs: From<&'a R>,
{
    CompiledQuery::compile(OperationArgs::from(request))?.execute(
        reader,
        source::SourceSession::new(source::Input::Raw(source)),
    )
}
#[cfg(test)]
mod tests;
