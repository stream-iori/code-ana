//! Query the Anatomist tables directly. Display entities are assembled only on reads.
use super::{Clock, ReadContext, diagnostics, graph_store};
use anyhow::{Context, Result, ensure};
use codeana_model::ExternalTargetEvidence;
use codeana_model::{
    AnalysisUnitId, AnnotationContext, AnnotationMetaEdge, AnnotationReader, BaselineNode,
    BaselineRelation, BaselineSummary, CommentReader, DependencyReader, DomainError, ErrorCode,
    Fact, FactAttributes, FactFilter, FactKind, Field, FileDependency, FileKey, GraphAccess,
    MAX_FACTS, Manifest, OverviewGroup, OverviewReader, Owner, ResourceBudget, Revision,
    SourceContext, SourcePositions, SourceUnit, key, rust,
};
use rusqlite::{Connection, OptionalExtension, params};
use rusqlite::{Row, types::ValueRef};
use serde_json::{Value as JsonValue, json};
use sha2::Digest;
use std::collections::{BTreeMap, BTreeSet};

fn text(row: &Row<'_>, column: &str) -> rusqlite::Result<String> {
    Ok(row.get::<_, Option<String>>(column)?.unwrap_or_default())
}
fn attributes(row: &Row<'_>) -> Result<BTreeMap<String, JsonValue>> {
    let mut values = BTreeMap::new();
    for i in 0..row.as_ref().column_count() {
        let column = row.as_ref().column_name(i)?;
        // These are physical dictionary/row identities, never public graph attributes.
        if column.ends_with("_pk")
            || (column == "id" && matches!(row.get_ref(i)?, ValueRef::Integer(_)))
        {
            continue;
        }
        let value = match row.get_ref(i)? {
            ValueRef::Null => JsonValue::Null,
            ValueRef::Text(s) => json!(std::str::from_utf8(s)?),
            ValueRef::Integer(n) => json!(n),
            ValueRef::Real(n) => json!(n),
            ValueRef::Blob(b) => json!(b.iter().map(|n| format!("{n:02x}")).collect::<String>()),
        };
        values.insert(column.to_owned(), value);
    }
    if let Some(JsonValue::String(metadata)) = values.get("metadata")
        && let Ok(JsonValue::Object(extra)) = serde_json::from_str(metadata)
    {
        for (k, v) in extra {
            values.entry(k).or_insert(v);
        }
    }
    Ok(values)
}
fn relation(raw: &str) -> String {
    match raw {
        "INHERITS" => "extends",
        "IMPLEMENTS" => "implements",
        "OVERRIDES" => "overrides",
        "CONTAINS" => "contains",
        "DECLARES" => "declares",
        "INITIALIZES" => "initializes",
        "CALLS" => "calls",
        "INJECTS" => "injects_possible",
        "WIRES" => "wires_possible",
        "CONFIGURES" => "config",
        _ => return raw.to_ascii_lowercase(),
    }
    .into()
}
fn upstream_relation(raw: &str) -> String {
    match raw {
        "extends" => "INHERITS",
        "implements" => "IMPLEMENTS",
        "injects_possible" => "INJECTS",
        "wires_possible" => "WIRES",
        "config" => "CONFIGURES",
        _ => return raw.to_ascii_uppercase(),
    }
    .into()
}

// Raw names stay on the public facts. Only filtering needs producer-specific roles.
fn relation_predicate(name: &str, values: &mut Vec<String>) -> &'static str {
    match name {
        "type_reference" => "(e.relation='TYPE_REFERENCE' OR (e.relation='REFERENCES' AND
            (e.semantic='type' OR (e.language='java' AND e.producer_id IN ('java-core','java-semantics')
            AND coalesce(json_extract(e.metadata,'$.via'),'')<>'reflection'))))",
        "reflection_lookup" => "(e.relation='REFLECTION_LOOKUP' OR (e.relation='REFERENCES' AND e.language='java' AND json_extract(e.metadata,'$.via')='reflection'))",
        "type_import" => "(e.relation='IMPORTS' AND e.semantic IN ('imports_type','imports_module_type'))",
        "type_export" => "(e.relation='EXPORTS' AND e.semantic IN ('exports_type','exports_module_type'))",
        _ => {values.push(upstream_relation(name)); "e.relation=?"}
    }
}

fn edge_predicate(relations: &[String], values: &mut Vec<String>) -> String {
    if relations.is_empty() {
        return String::new();
    }
    let alternatives = relations
        .iter()
        .map(|r| relation_predicate(r, values))
        .collect::<Vec<_>>()
        .join(" OR ");
    format!(" AND ({alternatives})")
}

#[derive(Default)]
pub(super) struct WorldSources {
    files: BTreeMap<String, String>,
    identity: BTreeMap<String, usize>,
    generic: String,
}
impl WorldSources {
    fn build(files: &[SourceUnit]) -> Self {
        let mut groups = BTreeMap::<&str, Vec<&str>>::new();
        let mut identity = BTreeMap::new();
        let mut generic = Vec::new();
        for (index, file) in files.iter().enumerate() {
            groups.entry(&file.world).or_default().push(&file.path);
            if file.language.is_empty() && file.world.is_empty() {
                generic.push(&file.path);
            }
            if !file.module.is_empty() && !identity.contains_key(&file.world) {
                identity.insert(file.world.clone(), index);
            }
        }
        Self {
            files: groups
                .into_iter()
                .map(|(world, paths)| (world.to_owned(), json!(paths).to_string()))
                .collect(),
            identity,
            generic: json!(generic).to_string(),
        }
    }
    pub(super) fn bytes(&self) -> u64 {
        (self
            .files
            .iter()
            .map(|(k, v)| 2 * k.len() + v.len() + 128)
            .sum::<usize>()
            + self.generic.len()) as u64
    }
}

struct Projection {
    kind: FactKind,
    world: &'static str,
    producer: &'static str,
    from: &'static str,
    id: &'static str,
    parent: &'static str,
    target: &'static str,
    source: &'static str,
    module: &'static str,
    scope: &'static str,
    name: &'static str,
    relation: &'static str,
}
impl Projection {
    fn accepts_id(&self, id: &str) -> bool {
        // Declaration IDs are producer-defined and may also start with these prefixes.
        id.starts_with(match self.kind {
            FactKind::ExternalSymbol => "external:",
            FactKind::Relation => "edge:",
            FactKind::CallSite => "call-site:",
            FactKind::CallTarget => "call-target:",
            FactKind::Facet => "annotation:",
            FactKind::Coverage => "coverage:",
            FactKind::Diagnostic => "diagnostic:",
            _ => return true,
        })
    }
    fn target_column(&self, ids: &[String]) -> &'static str {
        if ids.iter().any(|id| id.starts_with("external:")) {
            return self.target;
        }
        match self.kind {
            FactKind::CallTarget => "t.target_id",
            FactKind::Relation => "e.target_id",
            _ => self.target,
        }
    }
}
fn site_hash(id: &str) -> Option<&str> {
    let hash = id.strip_prefix("call-site:")?;
    (hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
    .then_some(hash)
}
fn projections(filter: &FactFilter) -> Vec<Projection> {
    let mut output = vec![
        Projection {
            kind: FactKind::Declaration,
            world: "n.world",
            producer: "n.producer_id",
            from: "nodes n",
            id: "n.id",
            parent: "coalesce((SELECT CASE WHEN min(source_id)=max(source_id) THEN min(source_id) END FROM edges WHERE relation='CONTAINS' AND target_id=n.id),'')",
            target: "''",
            source: "n.source_file",
            module: "n.module",
            scope: "n.scope",
            name: "n.label",
            relation: "''",
        },
        Projection {
            kind: FactKind::ExternalSymbol,
            world: "''",
            producer: "x.external_target_provider_id",
            from: "(SELECT DISTINCT external_target_fqn,external_target_language,external_target_provider_id FROM external_targets t WHERE EXISTS(SELECT 1 FROM external_target_uses u WHERE u.external_pk=t.external_pk)) x",
            id: "'external:'||x.external_target_fqn",
            parent: "''",
            target: "''",
            source: "''",
            module: "''",
            scope: "''",
            name: "x.external_target_fqn",
            relation: "''",
        },
        Projection {
            kind: FactKind::Relation,
            world: "e.world",
            producer: "e.producer_id",
            from: "edges e JOIN nodes n ON n.id=e.source_id",
            id: "'edge:'||CASE WHEN e.fact_hash IS NOT NULL THEN lower(hex(e.fact_hash)) ELSE hex(e.source_id)||':'||hex(coalesce(e.target_id,e.external_target_fqn))||':'||hex(e.relation)||':'||hex(coalesce(e.source_location,'')) END||':'||e.fact_ordinal",
            parent: "e.source_id",
            target: "coalesce(e.target_id,'external:'||e.external_target_fqn)",
            source: "e.source_file",
            module: "n.module",
            scope: "n.scope",
            name: "''",
            relation: "e.relation",
        },
        Projection {
            kind: FactKind::CallSite,
            world: "o.world",
            producer: "c.producer_id",
            from: "call_sites c JOIN call_site_owners o USING(owner_pk) JOIN nodes n ON n.id=o.caller_id",
            id: "'call-site:'||lower(hex(c.stable_hash))",
            parent: "o.caller_id",
            target: "''",
            source: "o.source_file",
            module: "n.module",
            scope: "n.scope",
            name: "coalesce(c.syntax_target,'')",
            relation: "'CALLS'",
        },
        Projection {
            kind: FactKind::CallTarget,
            world: "o.world",
            producer: "c.producer_id",
            from: "call_site_targets t JOIN call_sites c ON c.site_pk=t.call_site_pk JOIN call_site_owners o USING(owner_pk) JOIN nodes n ON n.id=o.caller_id",
            id: "'call-target:'||lower(hex(c.stable_hash))||':'||hex(coalesce(t.target_id,''))||':'||hex(coalesce(t.external_target_provider_id,''))||':'||hex(coalesce(t.external_target_fqn,''))",
            parent: "'call-site:'||lower(hex(c.stable_hash))",
            target: "coalesce(t.target_id,'external:'||t.external_target_fqn)",
            source: "o.source_file",
            module: "n.module",
            scope: "n.scope",
            name: "''",
            relation: "'CALLS'",
        },
        Projection {
            kind: FactKind::Facet,
            world: "a.world",
            producer: "a.producer_id",
            from: "annotations a JOIN nodes n ON n.id=a.node_id",
            id: "'annotation:'||lower(hex(a.fact_hash))||':'||a.fact_ordinal",
            parent: "a.node_id",
            target: "''",
            source: "a.source_file",
            module: "n.module",
            scope: "n.scope",
            name: "coalesce(a.annotation_fqn,a.raw_name)",
            relation: "'java.annotation'",
        },
        Projection {
            kind: FactKind::Coverage,
            world: "v.world",
            producer: "v.provider_id",
            from: "analysis_coverage v",
            id: "'coverage:'||v.provider_id||':'||v.source_file||':'||v.capability||CASE WHEN v.world='' THEN '' ELSE ':'||v.world END",
            parent: "''",
            target: "''",
            source: "v.source_file",
            module: "v.module",
            scope: "v.scope",
            name: "v.capability",
            relation: "''",
        },
        Projection {
            kind: FactKind::Diagnostic,
            world: "d.world",
            producer: "d.provider_id",
            from: "index_diagnostics d",
            id: "'diagnostic:'||d.id",
            parent: "''",
            target: "''",
            source: "coalesce(d.source_file,'')",
            module: "coalesce(d.module,'')",
            scope: "coalesce(d.scope,'')",
            name: "d.code",
            relation: "''",
        },
    ];
    if !filter.kinds.is_empty() {
        output.retain(|p| {
            filter.kinds.contains(&p.kind)
                || p.kind == FactKind::Relation && filter.kinds.contains(&FactKind::Reference)
                || p.kind == FactKind::Declaration && filter.kinds.contains(&FactKind::Facet)
        });
    }
    output
}

fn external_scope(filter: &FactFilter, values: &mut Vec<String>) -> String {
    let mut predicate = String::new();
    for (column, value) in [
        ("world", &filter.world),
        ("module", &filter.module),
        ("scope", &filter.scope),
    ] {
        if let Some(value) = value {
            predicate.push_str(&format!(" AND u.{column}=?"));
            values.push(value.clone());
        }
    }
    predicate
}

fn decode_external(value: Option<String>) -> Result<ExternalTargetEvidence> {
    match value.as_deref() {
        Some(value) => Ok(serde_json::from_str(value)?),
        None => Ok(ExternalTargetEvidence::default()),
    }
}

/// Immutable revision metadata; no extra graph table or index is introduced.
pub(crate) fn overview_counts(
    db: &Connection,
    verified: &BTreeMap<String, u64>,
) -> Result<BTreeMap<String, u64>> {
    let mut counts = BTreeMap::new();
    for p in projections(&FactFilter::default()) {
        let table = match p.kind {
            FactKind::Declaration => "nodes",
            FactKind::Relation => "edges",
            FactKind::CallSite => "call_sites",
            FactKind::CallTarget => "call_site_targets",
            FactKind::Facet => "annotations",
            FactKind::Coverage => "graph_analysis_coverage",
            FactKind::Diagnostic => "graph_index_diagnostics",
            _ => p.from,
        };
        let count = match verified.get(table) {
            Some(&count) => count,
            None => db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| {
                r.get::<_, i64>(0).map(|count| count as u64)
            })?,
        };
        counts.insert(p.kind.name().into(), count);
    }
    Ok(counts)
}

impl ReadContext {
    pub fn with_budget(mut self, budget: ResourceBudget) -> Self {
        self.budget = Some(budget);
        self
    }
    fn charge_row(&self, row: &rusqlite::Row<'_>) -> Result<()> {
        if self.budget.is_none() && self.analysis_budget.is_none() {
            return Ok(());
        }
        let mut bytes = 0u64;
        for index in 0..row.as_ref().column_count() {
            bytes = bytes.saturating_add(match row.get_ref(index)? {
                rusqlite::types::ValueRef::Text(v) | rusqlite::types::ValueRef::Blob(v) => {
                    v.len() as u64
                }
                _ => 0,
            });
        }
        if let Some(budget) = &self.analysis_budget {
            budget
                .charge(4, 0, bytes.saturating_mul(8).saturating_add(1024))
                .map_err(DomainError::analysis)?;
        }
        self.charge(4, bytes.saturating_mul(2))?;
        Ok(())
    }

    fn admit_baseline_inputs(&self, sources: &[SourceUnit]) -> Result<()> {
        if let Some(budget) = &self.analysis_budget {
            let bytes = sources.iter().fold(0u64, |n, s| {
                n.saturating_add(1024 + 8 * (s.path.len() + s.world.len()) as u64)
            });
            budget
                .charge(sources.len() as u64, 0, bytes)
                .map_err(DomainError::analysis)?;
        }
        Ok(())
    }
    fn baseline_row(&self, row: &Row<'_>) -> rusqlite::Result<()> {
        self.charge_row(row)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(error.into()))
    }

    fn owner_for(&self, source: &str, module: &str, scope: &str) -> Owner {
        let world = self
            .sources
            .get(source)
            .map(|index| self.revision.manifest.files[*index].world.clone())
            .filter(|world| !world.is_empty())
            .unwrap_or_else(|| key("world", &[module, scope]));
        Owner {
            world: world.into(),
            producer: self.revision.producer.clone(),
            kind: "source".into(),
            id: source.into(),
        }
    }
    fn predicate(
        &self,
        p: &Projection,
        f: &FactFilter,
        after: &str,
        search: Option<&str>,
    ) -> Result<(String, Vec<String>)> {
        let mut sql = "1=1".to_owned();
        let mut values = Vec::new();
        if p.kind == FactKind::Coverage && f.incomplete_coverage_only {
            sql.push_str(" AND v.status IS NOT 'complete'");
        }
        let mut selectors = vec![
            (p.parent, &f.parent),
            (p.target_column(f.target.as_slice()), &f.target),
            (p.source, &f.source),
            (p.name, &f.name),
        ];
        if p.kind != FactKind::ExternalSymbol {
            selectors.extend([(p.module, &f.module), (p.scope, &f.scope)]);
        }
        for (column, value) in selectors {
            if let Some(v) = value {
                self.charge(1, v.len() as u64)?;
                if p.kind == FactKind::CallTarget
                    && column == p.parent
                    && let Some(hash) = site_hash(v)
                {
                    sql.push_str(" AND c.stable_hash=unhex(?)");
                    values.push(hash.into());
                    continue;
                }
                sql.push_str(&format!(" AND {column}=?"));
                values.push(v.clone());
            }
        }
        if p.kind == FactKind::Relation {
            sql.push_str(&edge_predicate(&f.edge_relations, &mut values));
        }
        if let Some(r) = &f.relation
            && p.kind != FactKind::Declaration
        {
            if p.kind == FactKind::Relation {
                sql.push_str(" AND ");
                sql.push_str(relation_predicate(r, &mut values));
            } else {
                sql.push_str(&format!(" AND {}=?", p.relation));
                values.push(if p.kind == FactKind::Facet {
                    r.clone()
                } else {
                    upstream_relation(r)
                });
            }
        }
        if !f.declaring_owners.is_empty() && p.kind != FactKind::Declaration {
            sql.push_str(" AND 0");
            return Ok((sql, values));
        }
        for (column, ids) in [
            ("display_declaring_owner", &f.declaring_owners),
            (p.id, &f.ids),
            (p.parent, &f.parents),
            (p.target_column(&f.targets), &f.targets),
            (p.source, &f.sources),
        ] {
            if !ids.is_empty() {
                ensure!(
                    ids.len() <= 1000,
                    codeana_model::DomainError::new(codeana_model::ErrorCode::SelectorBudget, "")
                );
                self.charge(ids.len() as u64, ids.iter().map(|s| s.len() as u64).sum())?;
                // Bound the correlated membership check to children of this batch.
                if column == "display_declaring_owner" {
                    sql.push_str(&format!(
                        " AND n.id IN (SELECT target_id FROM edges WHERE relation IN ('CONTAINS','DECLARES') AND source_id IN ({}))",
                        vec!["?";ids.len()].join(",")
                    ));
                    values.extend(ids.clone());
                }
                if ((p.kind == FactKind::CallSite && column == p.id)
                    || (p.kind == FactKind::CallTarget && column == p.parent))
                    && let Some(hashes) = ids
                        .iter()
                        .map(|id| site_hash(id))
                        .collect::<Option<Vec<_>>>()
                {
                    sql.push_str(&format!(
                        " AND c.stable_hash IN({})",
                        vec!["unhex(?)"; ids.len()].join(",")
                    ));
                    values.extend(hashes.into_iter().map(str::to_owned));
                    continue;
                }
                sql.push_str(&format!(
                    " AND {column} IN({})",
                    vec!["?"; ids.len()].join(",")
                ));
                values.extend(ids.clone());
            }
        }
        if let Some(world) = &f.world
            && p.kind != FactKind::ExternalSymbol
        {
            sql.push_str(&format!(" AND ({}='' OR {}=?)", p.world, p.world));
            values.push(world.clone());
            self.charge(self.revision.manifest.files.len() as u64, 0)?;
            let worlds = self
                .world_sources
                .get_or_init(|| WorldSources::build(&self.revision.manifest.files));
            let sources = worlds.files.get(world).map_or("[]", String::as_str);
            if let Some(index) = worlds.identity.get(world) {
                let identity = &self.revision.manifest.files[*index];
                sql.push_str(&format!(" AND ({} IN(SELECT value FROM json_each(?)) OR ({} IN(SELECT value FROM json_each(?)) AND {}=? AND {}=?))",p.source,p.source,p.module,p.scope));
                values.extend([
                    sources.to_owned(),
                    worlds.generic.clone(),
                    identity.module.clone(),
                    identity.scope.clone(),
                ]);
            } else {
                sql.push_str(&format!(
                    " AND {} IN(SELECT value FROM json_each(?))",
                    p.source
                ));
                values.push(sources.to_owned());
            }
        }
        if p.kind == FactKind::Declaration {
            if !f.kinds.is_empty() && !f.kinds.contains(&FactKind::Declaration) {
                sql.push_str(" AND n.domain='configuration'");
            }
            if let Some(r) = &f.relation {
                match r.as_str() {
                    "java.bean" => sql.push_str(" AND n.domain='configuration' AND n.kind='BEAN'"),
                    "java.spring.xml" => {
                        sql.push_str(" AND n.domain='configuration' AND n.kind<>'BEAN'")
                    }
                    _ => sql.push_str(" AND 0"),
                }
            }
            for (column, value) in [
                ("n.qualified_name", &f.qualified_name),
                ("n.symbol_id", &f.signature),
                ("n.package", &f.package),
            ] {
                if let Some(v) = value {
                    sql.push_str(&format!(" AND {column}=?"));
                    values.push(v.clone());
                }
            }
            if let Some(visibility) = f.visibility {
                sql.push_str(" AND n.visibility=?");
                values.push(visibility.as_str().into());
            }
            if let Some(prefix) = &f.package_prefix {
                sql.push_str(" AND (n.package=? OR instr(n.package,?)=1)");
                values.extend([prefix.clone(), format!("{prefix}.")]);
            }
            if let Some(synthetic) = f.synthetic {
                sql.push_str(" AND n.synthetic=CAST(? AS INTEGER)");
                values.push(i32::from(synthetic).to_string());
            }
            if let Some(kind) = &f.entity_kind {
                sql.push_str(" AND (n.entity_kind=? OR n.language_kind=? OR n.kind=?)");
                values.extend([kind.clone(), kind.clone(), kind.clone()]);
            }
            if let Some(annotation) = &f.annotation {
                sql.push_str(" AND EXISTS(SELECT 1 FROM annotations a WHERE a.node_id=n.id AND (a.annotation_fqn=? OR a.raw_name=?))");
                values.extend([annotation.clone(), annotation.clone()]);
            }
            if let Some(search) = search {
                let expression = if search
                    .chars()
                    .any(|c| c.is_ascii_whitespace() || "\"():*-".contains(c))
                {
                    search.to_owned()
                } else {
                    format!("\"{}\"*", search.replace('"', "\"\""))
                };
                sql.push_str(
                    " AND n.id IN(SELECT id FROM graph_nodes WHERE node_pk IN(SELECT rowid FROM node_names WHERE node_names MATCH ?))",
                );
                values.push(expression);
            }
        } else if p.kind == FactKind::ExternalSymbol {
            let scope = external_scope(f, &mut values);
            if !scope.is_empty() {
                sql.push_str(&format!(
                    " AND EXISTS(SELECT 1 FROM external_target_uses u
                    JOIN external_targets et USING(external_pk)
                    WHERE et.external_target_fqn=x.external_target_fqn
                      AND et.external_target_provider_id IS x.external_target_provider_id{scope})"
                ));
            }
            if let Some(signature) = &f.signature {
                sql.push_str(" AND x.external_target_fqn=?");
                values.push(signature.clone());
            }
            if f.package.is_some()
                || f.package_prefix.is_some()
                || f.visibility.is_some()
                || f.synthetic.is_some()
                || f.entity_kind.is_some()
                || search.is_some()
            {
                sql.push_str(" AND 0");
            }
        } else if f.signature.is_some()
            || f.package.is_some()
            || f.package_prefix.is_some()
            || f.visibility.is_some()
            || f.synthetic.is_some()
            || f.entity_kind.is_some()
            || search.is_some()
        {
            sql.push_str(" AND 0");
        }
        if !after.is_empty() {
            sql.push_str(&format!(" AND {}>?", p.id));
            values.push(after.into());
        }
        Ok((sql, values))
    }
    fn external_evidence(
        &self,
        id: &str,
        provider: &str,
        filter: &FactFilter,
    ) -> Result<ExternalTargetEvidence> {
        let mut values = vec![id.to_owned(), provider.to_owned()];
        let scope = external_scope(filter, &mut values);
        let sql = format!(
            "SELECT DISTINCT ev.value FROM external_target_uses u
            JOIN external_targets x USING(external_pk)
            LEFT JOIN external_evidence_values ev USING(evidence_pk)
            WHERE x.external_target_fqn=? AND coalesce(x.external_target_provider_id,'')=?{scope}"
        );
        let mut stmt = self.connection.prepare_cached(&sql)?;
        let mut rows = stmt.query(rusqlite::params_from_iter(values))?;
        let mut distinct = Vec::new();
        while let Some(row) = rows.next()? {
            self.charge_row(row)?;
            if let Some(value) = row.get(0)? {
                distinct.push(decode_external(Some(value))?);
            }
        }
        Ok(ExternalTargetEvidence::consensus(&distinct))
    }

    fn display(&self, p: &Projection, row: &Row<'_>, filter: &FactFilter) -> Result<Fact> {
        let id = text(row, "display_id")?;
        let source = text(row, "display_source")?;
        let module = text(row, "display_module")?;
        let scope = text(row, "display_scope")?;
        let mut attrs = attributes(row)?;
        let mut kind = p.kind;
        let mut signature = String::new();
        let mut status = String::new();
        let mut name = text(row, "display_name")?;
        let mut relation_name = text(row, "display_relation")?;
        let mut complete = true;
        let mut resolved = false;
        let mut external = None;
        match p.kind {
            FactKind::Declaration => {
                signature = text(row, "symbol_id")?;
                attrs.insert("element_kind".into(), json!(text(row, "kind")?));
                attrs.insert("upstream_id".into(), json!(signature));
                attrs.insert(
                    "schema_version".into(),
                    json!(graph_store::SOURCE_SCHEMA_VERSION),
                );
                for col in ["modifiers", "declared_modifiers", "implicit_modifiers"] {
                    if let Some(JsonValue::String(s)) = attrs.get(col) {
                        attrs.insert(col.into(), serde_json::from_str(s).unwrap_or(json!([])));
                    }
                }
                for col in ["direct_member", "synthetic", "binding_resolved"] {
                    if let Some(n) = attrs.get(col).and_then(JsonValue::as_i64) {
                        attrs.insert(col.into(), json!(n != 0));
                    }
                }
                resolved = attrs
                    .get("binding_resolved")
                    .and_then(JsonValue::as_bool)
                    .unwrap_or(false);
                if text(row, "domain")? == "configuration" {
                    kind = FactKind::Facet;
                    relation_name = match text(row, "kind")?.as_str() {
                        "BEAN" => "java.bean",
                        _ => "java.spring.xml",
                    }
                    .into();
                }
            }
            FactKind::ExternalSymbol => {
                signature = text(row, "external_target_fqn")?;
                attrs.insert("availability".into(), json!("external"));
                external = Some(self.external_evidence(
                    &signature,
                    &text(row, "display_producer")?,
                    filter,
                )?);
                status = "external".into();
                complete = false;
            }
            FactKind::Relation => {
                relation_name = relation(&relation_name);
                resolved = text(row, "confidence")? == "EXTRACTED";
                status = if resolved { "resolved" } else { "possible" }.into();
                attrs.insert(
                    "upstream_relation".into(),
                    json!(text(row, "display_relation")?),
                );
                attrs.insert(
                    "upstream_confidence".into(),
                    json!(text(row, "confidence")?),
                );
            }
            FactKind::CallSite | FactKind::CallTarget => {
                let raw = text(row, "resolution_status")?;
                resolved = raw == "exact";
                status = if resolved {
                    "resolved"
                } else if raw == "unresolved" {
                    "unresolved"
                } else {
                    "possible"
                }
                .into();
                attrs.insert("resolution_status".into(), json!(raw));
                attrs.insert("dispatch".into(), json!(text(row, "dispatch_kind")?));
                attrs.insert(
                    "receiver_static_type".into(),
                    json!(text(row, "receiver_static_type")?),
                );
                relation_name = "calls".into();
            }
            FactKind::Facet => {
                let resolution = text(row, "resolution_status")?;
                complete = resolution == "exact" && !text(row, "annotation_fqn")?.is_empty();
                resolved = complete;
                status = if complete { "complete" } else { "possible" }.into();
                attrs.insert("annotation".into(), json!(text(row, "annotation_fqn")?));
                attrs.insert("raw_name".into(), json!(text(row, "raw_name")?));
                if let Some(JsonValue::String(s)) = attrs.get("attributes")
                    && let Ok(value) = serde_json::from_str::<JsonValue>(s)
                {
                    attrs.insert("values".into(), value);
                }
                attrs.insert("schema_version".into(), json!(2));
            }
            FactKind::Coverage => {
                status = text(row, "status")?;
                complete = status == "complete";
            }
            FactKind::Diagnostic => {
                name = text(row, "code")?;
                attrs.insert(
                    "count".into(),
                    json!(row.get::<_, i64>("occurrence_count")?),
                );
            }
            _ => {}
        }
        if matches!(p.kind, FactKind::Relation | FactKind::CallTarget)
            && !text(row, "external_target_fqn")?.is_empty()
        {
            external = Some(decode_external(row.get("external_evidence")?)?);
        }
        attrs.remove("external_evidence");
        // A span is a single piece of evidence. Never combine coordinates from different spans.
        let range = |prefix: &str| {
            let mut range = serde_json::Map::new();
            for key in ["begin_line", "begin_column", "end_line", "end_column"] {
                let v = attrs.get(&format!("{prefix}{key}"))?.as_i64()?;
                if v <= 0 {
                    return None;
                }
                range.insert(key.into(), json!(v));
            }
            Some(JsonValue::Object(range))
        };
        let node = range("");
        let declaration = range("declaration_");
        if p.kind == FactKind::Declaration {
            let region = text(row, "declaration_kind")? == "source_region"
                || text(row, "kind")? == "SOURCE_REGION";
            if let Some(body) = declaration {
                if region {
                    attrs.insert("region_range".into(), body.clone());
                } else if let Some(name) = node
                    && name != body
                    && (name["begin_line"] != name["end_line"]
                        || name["begin_column"] != name["end_column"])
                {
                    attrs.insert("name_range".into(), name);
                }
                attrs.insert("declaration_range".into(), body.clone());
                attrs.insert("source_range".into(), body);
            } else if let Some(node) = node {
                attrs.insert("source_range".into(), node);
            }
        } else if let Some(site) = node {
            if matches!(p.kind, FactKind::CallSite | FactKind::CallTarget) {
                attrs.insert("site_range".into(), site.clone());
            }
            attrs.insert("source_range".into(), site);
        }
        let span = attrs
            .get("fixture_span")
            .and_then(|v| serde_json::from_value(v.clone()).ok());
        let endpoint = text(row, "display_parent")?;
        let link = |role| {
            if kind == role {
                endpoint.clone()
            } else {
                String::new()
            }
        };
        let declaring_owner = match attrs.remove("display_declaring_owner") {
            Some(JsonValue::String(id)) if id.is_empty() => {
                attrs.insert("owner_issue".into(), json!("owner_ambiguous"));
                String::new()
            }
            Some(JsonValue::String(id)) => id,
            _ => String::new(),
        };
        Ok(Fact {
            id: id.into(),
            kind,
            owner: {
                let mut owner = self.owner_for(&source, &module, &scope);
                let world = text(row, "display_world")?;
                if !world.is_empty() {
                    owner.world = world.into();
                }
                let producer = text(row, "display_producer")?;
                if !producer.is_empty() {
                    owner.producer = producer;
                }
                owner
            },
            source,
            span,
            name,
            signature,
            lexical_parent: link(FactKind::Declaration),
            declaring_owner,
            caller: link(FactKind::CallSite),
            call_site: link(FactKind::CallTarget),
            subject: link(FactKind::Facet),
            source_id: link(FactKind::Relation),
            target: text(row, "display_target")?,
            relation: relation_name,
            status: status.into(),
            origin: if text(row, "display_producer")? == "rust-core" {
                "rust-analyzer"
            } else {
                "anatomist"
            }
            .into(),
            evidence_complete: complete,
            declaration_resolved: resolved,
            target_kind: external.as_ref().map(|e| e.target_kind),
            target_origin: external.map(|e| e.target_origin),
            attributes: FactAttributes::from_wire_map(attrs)?,
        })
    }
    // Keep search predicates and row budgets identical. Identity-only scans never decode metadata.
    fn stream_ids(
        &self,
        text: &str,
        f: &FactFilter,
        emit: &mut dyn FnMut(Vec<String>) -> bool,
    ) -> Result<()> {
        ensure!(
            f.sources.len() <= 1000,
            DomainError::new(ErrorCode::SelectorBudget, "")
        );
        let mut f = f.clone();
        f.kinds = vec![FactKind::Declaration];
        let p = projections(&f)
            .into_iter()
            .find(|p| p.kind == FactKind::Declaration)
            .context("declaration projection")?;
        let (predicate, values) =
            self.predicate(&p, &f, "", (!text.trim().is_empty()).then_some(text))?;
        let sql = format!("SELECT n.id FROM nodes n WHERE {predicate} ORDER BY n.id");
        let mut stmt = self.connection.prepare_cached(&sql)?;
        let mut rows = stmt.query(rusqlite::params_from_iter(values))?;
        let mut batch = Vec::with_capacity(500);
        while let Some(row) = rows.next()? {
            if let Err(error) = self.charge_row(row) {
                if self.resource_exhausted() {
                    break;
                }
                return Err(error);
            }
            batch.push(row.get(0)?);
            if batch.len() == 500 && !emit(std::mem::take(&mut batch)) {
                return Ok(());
            }
        }
        if !batch.is_empty() {
            emit(batch);
        }
        Ok(())
    }
    fn graph_scan(
        &self,
        f: &FactFilter,
        after: &str,
        limit: usize,
        search: Option<&str>,
    ) -> Result<Vec<Fact>> {
        self.scan_with_metrics(f, after, limit, search, None)
    }
    fn scan_with_metrics(
        &self,
        f: &FactFilter,
        after: &str,
        limit: usize,
        search: Option<&str>,
        emit: Option<&mut dyn FnMut(Vec<Fact>) -> bool>,
    ) -> Result<Vec<Fact>> {
        if !diagnostics::detailed() {
            return self.graph_scan_rows(f, after, limit, search, None, emit);
        }
        let trace = diagnostics::current();
        let detailed = trace.trace_id.is_some();
        let mut steps = 0;
        let counter = detailed.then(|| self.cache_miss_count()).flatten();
        let clock = detailed.then(Clock::sync);
        let result = self.graph_scan_rows(
            f,
            after,
            limit,
            search,
            detailed.then_some(&mut steps),
            emit,
        );
        if let Some(clock) = clock {
            let clock = clock.stop();
            trace.phase("graph_scan", clock);
            let misses = counter.and_then(|before| self.cache_miss_count()?.checked_sub(before));
            trace.event(
                "graph_scan_metrics",
                None,
                clock,
                serde_json::json!({
                    "vm_steps": steps, "cache_misses": misses, "complete": result.is_ok(),
                }),
            );
        }
        result
    }

    fn cache_miss_count(&self) -> Option<u32> {
        let mut current = 0;
        let mut highest = 0;
        // Read a counter on this request's exclusively borrowed SQLite handle.
        // SAFETY: the SQLite connection is exclusively borrowed. Both counters are writable for
        // the call and the handle stays live.
        let status = unsafe {
            rusqlite::ffi::sqlite3_db_status(
                self.connection.handle(),
                rusqlite::ffi::SQLITE_DBSTATUS_CACHE_MISS,
                &mut current,
                &mut highest,
                0,
            )
        };
        (status == rusqlite::ffi::SQLITE_OK)
            .then(|| u32::try_from(current).ok())
            .flatten()
    }

    fn graph_scan_rows(
        &self,
        f: &FactFilter,
        after: &str,
        limit: usize,
        search: Option<&str>,
        mut steps: Option<&mut u64>,
        mut emit: Option<&mut dyn FnMut(Vec<Fact>) -> bool>,
    ) -> Result<Vec<Fact>> {
        ensure!(
            limit > 0 && limit <= MAX_FACTS + 1,
            codeana_model::DomainError::new(codeana_model::ErrorCode::InvalidScanBatch, "")
        );
        if f.relation
            .as_deref()
            .is_some_and(|r| matches!(r, "java.type" | "java.binding" | "java.syntax"))
        {
            anyhow::bail!(codeana_model::DomainError::new(
                codeana_model::ErrorCode::UnsupportedCapability,
                "raw Java model persistence removed".to_string()
            ));
        }
        let mut result = Vec::new();
        if self.resource_exhausted() {
            return Ok(result);
        }
        for ids in [
            &f.ids,
            &f.parents,
            &f.declaring_owners,
            &f.targets,
            &f.sources,
        ] {
            ensure!(
                ids.len() <= 1000,
                DomainError::new(ErrorCode::SelectorBudget, "")
            );
        }
        for p in projections(f) {
            if !f.ids.is_empty() && !f.ids.iter().any(|id| p.accepts_id(id)) {
                continue;
            }
            if self.resource_exhausted() {
                break;
            }
            let (predicate, mut values) = match self.predicate(&p, f, after, search) {
                Ok(value) => value,
                Err(e)
                    if e.downcast_ref::<DomainError>()
                        .is_some_and(|e| e.code == ErrorCode::ComputationLimit) =>
                {
                    break;
                }
                Err(e) => return Err(e),
            };
            let columns = match p.kind {
                FactKind::Declaration => "n.*,
                    (SELECT CASE WHEN count(*)=0 THEN NULL WHEN min(e.source_id)=max(e.source_id) THEN min(e.source_id) ELSE '' END
                     FROM edges e JOIN nodes t ON t.id=e.source_id
                     WHERE e.target_id=n.id AND t.world=n.world AND t.language=n.language
                       AND (e.relation='DECLARES' OR (e.relation='CONTAINS'
                         AND (n.declaring_type IN (t.id,t.symbol_id)
                           OR (n.direct_member=1 AND t.kind IN ('CLASS','INTERFACE','ANNOTATION','ANNOTATION_TYPE','ENUM','RECORD','ANONYMOUS_CLASS','class','interface','struct','enum','union','impl','trait','type'))))))
                    AS display_declaring_owner",
                FactKind::ExternalSymbol => "x.*",
                FactKind::Relation => "e.*",
                FactKind::CallSite => "c.*",
                FactKind::CallTarget => {
                    "t.*,c.dispatch_kind,c.receiver_static_type,c.begin_line,c.begin_column,c.end_line,c.end_column"
                }
                FactKind::Facet => "a.*",
                FactKind::Coverage => "v.*",
                FactKind::Diagnostic => "d.*",
                _ => unreachable!(),
            };
            let mut sql = format!(
                "SELECT {columns},{} AS display_id,{} AS display_parent,{} AS display_target,{} AS display_source,{} AS display_module,{} AS display_scope,{} AS display_name,{} AS display_relation,{} AS display_world,{} AS display_producer FROM {} WHERE {predicate} ORDER BY {}",
                p.id,
                p.parent,
                p.target,
                p.source,
                p.module,
                p.scope,
                p.name,
                p.relation,
                p.world,
                p.producer,
                p.from,
                p.id
            );
            if emit.is_none() {
                sql.push_str(" LIMIT ?");
                values.push(limit.to_string());
            }
            let mut statement = self.connection.prepare_cached(&sql)?;
            statement.reset_status(rusqlite::StatementStatus::VmStep);
            let mut rows = statement.query(rusqlite::params_from_iter(values))?;
            while let Some(row) = rows.next()? {
                if let Err(e) = self.charge_row(row) {
                    if e.downcast_ref::<DomainError>()
                        .is_some_and(|e| e.code == ErrorCode::ComputationLimit)
                    {
                        break;
                    }
                    return Err(e);
                }
                result.push(self.display(&p, row, f)?);
                // Only the declaration projection has a single, globally ordered cursor.
                if let Some(emit) = emit.as_mut()
                    && result.len() == limit
                    && !emit(std::mem::take(&mut result))
                {
                    break;
                }
            }
            drop(rows);
            if let Some(steps) = steps.as_deref_mut() {
                *steps += u64::try_from(statement.get_status(rusqlite::StatementStatus::VmStep))
                    .unwrap_or_default();
            }
        }
        result.sort_by(|a, b| a.id.cmp(&b.id));
        result.truncate(limit);
        Ok(result)
    }
    pub fn baseline_summary(&self) -> Result<BaselineSummary> {
        self.baseline_summary_selected(None, None)
    }
    fn baseline_summary_selected(
        &self,
        inputs: Option<&[SourceUnit]>,
        unit: Option<&AnalysisUnitId>,
    ) -> Result<BaselineSummary> {
        self.admit_baseline_inputs(inputs.unwrap_or(&self.revision.manifest.files))?;
        let selected = inputs
            .map(|files| {
                serde_json::to_string(
                    &files
                        .iter()
                        .map(|s| (&s.path, &s.world))
                        .collect::<Vec<_>>(),
                )
            })
            .transpose()?;
        let owners = inputs.map(|files| {
            files
                .iter()
                .map(|s| (s.path.as_str(), s.world.as_str()))
                .collect::<BTreeSet<_>>()
        });
        let owns = |path: &str, world: &str| {
            owners
                .as_ref()
                .is_none_or(|owners| owners.contains(&(path, world)))
        };
        let mut contexts = BTreeMap::new();
        let mut statement = self.connection.prepare(
            "SELECT substr(key,17),value FROM project_meta WHERE key LIKE 'codeana.context.%' AND (?1 IS NULL OR substr(key,17) IN (SELECT json_extract(value,'$[1]') FROM json_each(?1)))",
        )?;
        for row in statement.query_map([selected.as_deref()], |r| {
            self.baseline_row(r)?;
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })? {
            let (k, v) = row?;
            if inputs.is_none_or(|files| files.iter().any(|s| s.world == k)) {
                contexts.insert(k, v);
            }
        }
        let mut nodes = Vec::new();
        let mut statement = self.connection.prepare(
            "SELECT n.id,n.symbol_id,n.kind,n.module,n.scope,n.source_file,n.metadata,n.world,
              EXISTS(SELECT 1 FROM node_units m JOIN unit_catalog u USING(unit_pk) JOIN graph_nodes p ON p.node_pk=m.node_pk WHERE p.id=n.id AND u.unit_id=?1)
              FROM nodes n WHERE ?2 IS NULL OR (n.source_file,n.world) IN (SELECT json_extract(value,'$[0]'),json_extract(value,'$[1]') FROM json_each(?2))
              OR n.source_file='' AND EXISTS(SELECT 1 FROM node_units m JOIN unit_catalog u USING(unit_pk) JOIN graph_nodes p ON p.node_pk=m.node_pk WHERE p.id=n.id AND u.unit_id=?1) ORDER BY n.id",
        )?;
        for row in statement.query_map(
            params![unit.map(|u| u.as_str()).unwrap_or(""), selected.as_deref()],
            |r| {
                self.baseline_row(r)?;
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, bool>(8)?,
                ))
            },
        )? {
            let (id, symbol, kind, module, scope, source, metadata, world, global_member) = row?;
            if !(owns(&source, &world) || source.is_empty() && global_member) {
                continue;
            }
            let owner = self.owner_for(&source, &module, &scope);
            let global = source.is_empty();
            nodes.push(BaselineNode {
                id,
                symbol_id: symbol,
                kind,
                module,
                scope,
                source_file: source,
                metadata,
                world: if world.is_empty() && !global {
                    owner.world.to_string()
                } else {
                    world
                },
            });
        }
        let mut relations = Vec::new();
        let mut statement=self.connection.prepare("SELECT n.symbol_id,coalesce(t.symbol_id,e.external_target_fqn),e.relation,n.source_file,n.world,
            EXISTS(SELECT 1 FROM graph_edges g JOIN unit_catalog u USING(unit_pk) WHERE g.id=e.id AND u.unit_id=?1)
            FROM edges e JOIN nodes n ON n.id=e.source_id LEFT JOIN nodes t ON t.id=e.target_id WHERE e.relation IN('INHERITS','IMPLEMENTS') AND (?2 IS NULL OR (n.source_file,n.world) IN(SELECT json_extract(value,'$[0]'),json_extract(value,'$[1]') FROM json_each(?2)) OR n.source_file='' AND EXISTS(SELECT 1 FROM graph_edges g JOIN unit_catalog u USING(unit_pk) WHERE g.id=e.id AND u.unit_id=?1)) ORDER BY e.source_id,e.relation,e.target_id,e.external_target_fqn")?;
        for row in statement.query_map(
            params![unit.map(|u| u.as_str()).unwrap_or(""), selected.as_deref()],
            |r| {
                self.baseline_row(r)?;
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, bool>(5)?,
                ))
            },
        )? {
            let (source, target, relation, file, world, global_member) = row?;
            if !(owns(&file, &world) || file.is_empty() && global_member) {
                continue;
            }
            if let Some(target) = target {
                relations.push(BaselineRelation {
                    source_symbol: source,
                    target_symbol: target,
                    relation,
                    source_file: file,
                });
            }
        }
        let rust_states = self.read_rust_states(inputs)?;
        Ok(BaselineSummary {
            rust_states,
            contexts,
            nodes,
            type_relations: relations,
            files: inputs.unwrap_or(&self.revision.manifest.files).to_vec(),
            changed_sources: None,
        })
    }
    fn read_rust_states(&self, sources: Option<&[SourceUnit]>) -> Result<Vec<rust::SourceState>> {
        self.admit_baseline_inputs(sources.unwrap_or(&self.revision.manifest.files))?;
        let selected = sources
            .map(|sources| {
                serde_json::to_string(
                    &sources
                        .iter()
                        .map(|s| (&s.path, &s.world))
                        .collect::<Vec<_>>(),
                )
            })
            .transpose()?;
        let mut states = BTreeMap::new();
        let mut query = self.connection.prepare(
            "WITH selected AS (SELECT json_extract(value, '$[0]') AS file, json_extract(value, '$[1]') AS world FROM json_each(?1))
             SELECT s.source_file,s.world,s.state FROM selected p JOIN rust_source_states s ON s.source_file=p.file AND s.world=p.world
             UNION ALL SELECT source_file,world,state FROM rust_source_states WHERE ?1 IS NULL ORDER BY world,source_file",
        )?;
        for row in query.query_map([selected.as_deref()], |r| {
            self.baseline_row(r)?;
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })? {
            let (file, world, text) = row?;
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Metadata {
                file: String,
                world: String,
                source_hash: String,
                interface_hash: String,
                names: Vec<String>,
            }
            let metadata: Metadata = serde_json::from_str(&text)?;
            ensure!(
                metadata.file == file && metadata.world == world,
                "RUST_STATE_IDENTITY"
            );
            let state = rust::SourceState {
                file: metadata.file,
                world: metadata.world,
                source_hash: metadata.source_hash,
                interface_hash: metadata.interface_hash,
                names: metadata.names,
                dependencies: vec![],
            };
            states.insert((world, file), state);
        }
        let mut query = self.connection.prepare("WITH selected AS (SELECT json_extract(value, '$[0]') AS file, json_extract(value, '$[1]') AS world FROM json_each(?1))
            SELECT d.source_file,d.world,d.kind,d.target_world,d.target_key FROM selected p JOIN rust_analysis_dependencies d ON d.source_file=p.file AND d.world=p.world
            UNION ALL SELECT source_file,world,kind,target_world,target_key FROM rust_analysis_dependencies WHERE ?1 IS NULL ORDER BY world,source_file,kind,target_world,target_key")?;
        for row in query.query_map([selected.as_deref()], |r| {
            self.baseline_row(r)?;
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })? {
            let (file, world, kind, target_world, key) = row?;
            let state = states
                .get_mut(&(world, file))
                .context("RUST_DEPENDENCY_OWNER_MISSING")?;
            state.dependencies.push(rust::Dependency {
                kind: serde_json::from_value(serde_json::Value::String(kind))?,
                world: target_world,
                key,
            });
        }
        let mut result = states.into_values().collect::<Vec<_>>();
        for state in &mut result {
            state.dependencies.sort();
            state.dependencies.dedup();
        }
        Ok(result)
    }
    pub fn rust_baseline_summary(&self) -> Result<BaselineSummary> {
        let rust_states = self.read_rust_states(None)?;
        Ok(BaselineSummary {
            rust_states,
            files: self.revision.manifest.files.clone(),
            ..Default::default()
        })
    }
    pub fn rust_baseline_summary_for(&self, unit: &AnalysisUnitId) -> Result<BaselineSummary> {
        let owner = self
            .revision
            .unit_ownership
            .as_ref()
            .and_then(|ledger| ledger.units.iter().find(|u| &u.unit == unit))
            .context("UNIT_OWNERSHIP_BASELINE_UNIT")?;
        let rust_states = self.read_rust_states(Some(&owner.sources))?;
        Ok(BaselineSummary {
            rust_states,
            files: owner.inputs.clone(),
            ..Default::default()
        })
    }
    pub fn baseline_summary_for(
        &self,
        next: &Manifest,
        unit: &AnalysisUnitId,
    ) -> Result<BaselineSummary> {
        let previous = match &self.revision.unit_ownership {
            Some(ledger) => {
                &ledger
                    .units
                    .iter()
                    .find(|u| &u.unit == unit)
                    .context("UNIT_OWNERSHIP_BASELINE_UNIT")?
                    .inputs
            }
            None => &self.revision.manifest.files,
        };
        self.admit_baseline_inputs(previous)?;
        self.admit_baseline_inputs(&next.files)?;
        // Java's descriptor uses paths, but closure construction must retain worlds.
        // Auxiliary inputs are included only when this unit declared them.
        let before: BTreeMap<_, _> = previous
            .iter()
            .map(|s| ((s.path.clone(), s.world.clone()), s))
            .collect();
        let after: BTreeMap<_, _> = next
            .files
            .iter()
            .map(|s| ((s.path.clone(), s.world.clone()), s))
            .collect();
        let mut changed: BTreeSet<(String, String)> = before
            .keys()
            .chain(after.keys())
            .filter(|owner| before.get(*owner) != after.get(*owner))
            .cloned()
            .collect();
        let membership = before.keys().any(|p| !after.contains_key(p))
            || after.keys().any(|p| !before.contains_key(p));
        let controls = changed
            .iter()
            .any(|(p, _)| p.ends_with("lombok.config") || p.ends_with("pom.xml"));
        if membership || controls {
            changed.extend(
                next.files
                    .iter()
                    .filter(|s| s.language == "java")
                    .map(|s| (s.path.clone(), s.world.clone())),
            );
        } else {
            let mut pending = changed.clone();
            let mut statement=self.connection.prepare("SELECT DISTINCT p.path,w.value FROM graph_file_dependencies d JOIN source_files p ON p.file_pk=d.source_file JOIN source_files t ON t.file_pk=d.depends_on_file JOIN unit_catalog u USING(unit_pk) JOIN worlds w ON w.world_pk=d.world WHERE t.path=? AND d.target_world=(SELECT world_pk FROM worlds WHERE value=?) AND (u.unit_id=? OR d.unit_pk=0) ORDER BY p.path,w.value")?;
            let mut symbols = self.connection.prepare(
                "SELECT id,symbol_id FROM nodes WHERE source_file=? AND world=? ORDER BY id",
            )?;
            let mut dependencies=self.connection.prepare("SELECT DISTINCT p.path,w.value FROM graph_symbol_dependencies d JOIN source_files p ON p.file_pk=d.source_file JOIN unit_catalog u USING(unit_pk) JOIN worlds w ON w.world_pk=d.world WHERE d.target_key=? AND (u.unit_id=? OR d.unit_pk=0) ORDER BY p.path,w.value")?;
            while let Some((target, world)) = pending.pop_first() {
                for row in
                    statement.query_map([target.as_str(), world.as_str(), unit.as_str()], |r| {
                        self.baseline_row(r)?;
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })?
                {
                    let source = row?;
                    if (before.contains_key(&source) || after.contains_key(&source))
                        && changed.insert(source.clone())
                    {
                        pending.insert(source);
                    }
                }
                for row in symbols.query_map([&target, &world], |r| {
                    self.baseline_row(r)?;
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })? {
                    let (id, symbol) = row?;
                    for value in [id, symbol] {
                        let hash = sha2::Sha256::digest(value.as_bytes());
                        for row in
                            dependencies.query_map(params![&hash[..8], unit.as_str()], |r| {
                                self.baseline_row(r)?;
                                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                            })?
                        {
                            let source = row?;
                            if (before.contains_key(&source) || after.contains_key(&source))
                                && changed.insert(source.clone())
                            {
                                pending.insert(source);
                            }
                        }
                    }
                }
            }
        }
        let mut summary = self.baseline_summary_selected(Some(previous), Some(unit))?;
        summary.changed_sources = Some(changed.into_iter().map(|(path, _)| path).collect());
        Ok(summary)
    }
}

impl SourceContext for ReadContext {
    fn source_positions(
        &self,
        source: &SourceUnit,
        text: &str,
    ) -> std::result::Result<Option<SourcePositions>, DomainError> {
        self.checkpoint_positions(source, text)
    }
    fn resource_budget(&self) -> Option<&ResourceBudget> {
        self.budget.as_ref()
    }
    fn manifest(&self) -> &Manifest {
        &self.revision.manifest
    }
    fn revision(&self) -> &Revision {
        &self.revision
    }
}
impl GraphAccess for ReadContext {
    fn entity_names(
        &self,
        ids: &[&str],
    ) -> std::result::Result<BTreeMap<String, String>, DomainError> {
        let fetch = || -> Result<_> {
            let mut labels = BTreeMap::new();
            let mut stmt=self.connection.prepare_cached("SELECT id,label FROM graph_nodes WHERE id IN (SELECT value FROM json_each(?)) AND label<>''")?;
            for chunk in ids.chunks(500) {
                let mut rows = stmt.query([serde_json::to_string(chunk)?])?;
                while let Some(row) = rows.next()? {
                    self.charge_row(row)?;
                    labels.insert(row.get(0)?, row.get(1)?);
                }
            }
            Ok(labels)
        };
        fetch().map_err(codeana_contracts::read_error)
    }
    fn reference_width(&self) -> std::result::Result<u8, DomainError> {
        crate::navigation::width(&self.connection).map_err(codeana_contracts::read_error)
    }
    fn reference_id(&self, prefix: &str) -> std::result::Result<String, DomainError> {
        crate::navigation::resolve(&self.connection, prefix).map_err(codeana_contracts::read_error)
    }
    fn comment_reader(&self) -> Option<&dyn CommentReader> {
        Some(self)
    }
    fn select(&self, f: &FactFilter) -> std::result::Result<Vec<Fact>, DomainError> {
        if self.budget.is_some() {
            let mut output = Vec::new();
            let mut after = String::new();
            loop {
                let rows = self
                    .graph_scan(f, &after, 500, None)
                    .map_err(codeana_contracts::read_error)?;
                let done = rows.len() < 500 || self.resource_exhausted();
                if let Some(last) = rows.last() {
                    after = last.id.to_string();
                }
                output.extend(rows);
                if done {
                    break;
                }
            }
            return Ok(output);
        }
        self.graph_scan(f, "", MAX_FACTS + 1, None)
            .and_then(|rows| {
                ensure!(
                    rows.len() <= MAX_FACTS,
                    DomainError::new(ErrorCode::QueryWorkBudget, "")
                );
                Ok(rows)
            })
            .map_err(codeana_contracts::read_error)
    }
    fn scan(
        &self,
        f: &FactFilter,
        after: &str,
        limit: usize,
    ) -> std::result::Result<Vec<Fact>, DomainError> {
        self.graph_scan(f, after, limit, None)
            .map_err(codeana_contracts::read_error)
    }
    fn visit_symbol_ids(
        &self,
        text: &str,
        filter: &FactFilter,
        emit: &mut dyn FnMut(Vec<String>) -> bool,
    ) -> std::result::Result<(), DomainError> {
        self.stream_ids(text, filter, emit)
            .map_err(codeana_contracts::read_error)
    }
    fn visit_symbols(
        &self,
        text: &str,
        f: &FactFilter,
        emit: &mut dyn FnMut(Vec<Fact>) -> bool,
    ) -> std::result::Result<(), DomainError> {
        let mut f = f.clone();
        f.kinds = vec![FactKind::Declaration];
        let tail = self
            .scan_with_metrics(
                &f,
                "",
                500,
                (!text.trim().is_empty()).then_some(text),
                Some(emit),
            )
            .map_err(codeana_contracts::read_error)?;
        if !tail.is_empty() {
            emit(tail);
        }
        Ok(())
    }
    fn scan_symbols(
        &self,
        text: &str,
        f: &FactFilter,
        after: &str,
        limit: usize,
    ) -> std::result::Result<Vec<Fact>, DomainError> {
        let mut f = f.clone();
        f.kinds = vec![FactKind::Declaration];
        self.graph_scan(&f, after, limit, (!text.trim().is_empty()).then_some(text))
            .map_err(codeana_contracts::read_error)
    }
    fn search_symbols(&self, text: &str) -> std::result::Result<Vec<Fact>, DomainError> {
        self.search_symbols_filtered(text, &FactFilter::default())
    }
    fn search_symbols_filtered(
        &self,
        text: &str,
        f: &FactFilter,
    ) -> std::result::Result<Vec<Fact>, DomainError> {
        self.scan_symbols(text, f, "", MAX_FACTS)
    }
}
impl AnnotationReader for ReadContext {
    fn annotation_context(
        &self,
        direct: &Fact,
    ) -> std::result::Result<AnnotationContext, DomainError> {
        (|| -> Result<_> {
            let unit = self.annotation_unit(direct)?;
            self.charge(1, 1024)?;
            let id: String = self.connection.query_row(
                "SELECT unit_id FROM unit_catalog WHERE unit_pk=?",
                [unit],
                |r| r.get(0),
            )?;
            Ok(AnnotationContext {
                unit: (unit != 0).then(|| id.into()),
                world: direct.owner.world.clone(),
                producer: direct.owner.producer.clone(),
            })
        })()
        .map_err(codeana_contracts::read_error)
    }
    fn annotation_meta_edges(
        &self,
        names: &[String],
        direct: &Fact,
    ) -> std::result::Result<Vec<AnnotationMetaEdge>, DomainError> {
        (|| -> Result<_> {
            ensure!(
                names.len() <= 500,
                DomainError::new(ErrorCode::AnnotationMetaKeyBudget, "")
            );
            if names.is_empty() {
                return Ok(Vec::new());
            }
            let unit = self.annotation_unit(direct)?;
            let placeholders = vec!["?"; names.len()].join(",");
            let sql = format!(
                "SELECT annotation_fqn,meta_annotation_fqn,min(raw_name),min(language),\
                 min(mechanism),min(resolution_status),min(producer_id) \
                 FROM annotation_meta_units WHERE unit_pk=? AND annotation_fqn IN({placeholders}) \
                 AND meta_annotation_fqn IS NOT NULL \
                 GROUP BY annotation_fqn,meta_annotation_fqn LIMIT 10001"
            );
            let mut statement = self.connection.prepare(&sql)?;
            let values = std::iter::once(&unit as &dyn rusqlite::ToSql)
                .chain(names.iter().map(|name| name as &dyn rusqlite::ToSql));
            let mut rows = statement.query(rusqlite::params_from_iter(values))?;
            let mut output = Vec::new();
            while let Some(row) = rows.next()? {
                self.charge_row(row)?;
                ensure!(
                    output.len() < 10000,
                    DomainError::new(ErrorCode::QueryWorkBudget, "")
                );
                let field = |index| -> Result<Field<String>> {
                    Ok(row
                        .get::<_, Option<String>>(index)?
                        .map(Field::Value)
                        .unwrap_or_default())
                };
                output.push(AnnotationMetaEdge {
                    annotation: row.get(0)?,
                    meta_annotation: row.get(1)?,
                    attributes: FactAttributes {
                        raw_name: field(2)?,
                        language: field(3)?,
                        mechanism: field(4)?,
                        resolution: field(5)?,
                        upstream_producer: field(6)?,
                        ..Default::default()
                    },
                });
            }
            Ok(output)
        })()
        .map_err(codeana_contracts::read_error)
    }
}
impl OverviewReader for ReadContext {
    fn count_by_kind(
        &self,
        f: &FactFilter,
    ) -> std::result::Result<BTreeMap<String, u64>, DomainError> {
        (|| -> Result<_> {
            self.charge(1, 0)?;
            let cached: Option<String> = self
                .connection
                .query_row(
                    "SELECT value FROM project_meta WHERE key='codeana.overview_counts'",
                    [],
                    |r| r.get(0),
                )
                .optional()?;
            let cached: Option<BTreeMap<String, u64>> = cached
                .map(|value| serde_json::from_str(&value))
                .transpose()?;
            let mut counts = BTreeMap::new();
            for p in projections(f) {
                let (sql, values) = self.predicate(&p, f, "", None)?;
                if sql == "1=1"
                    && let Some(count) = cached.as_ref().and_then(|map| map.get(p.kind.name()))
                {
                    counts.insert(p.kind.name().into(), *count);
                    continue;
                }
                let from = if sql == "1=1" {
                    match p.kind {
                        FactKind::Declaration => "nodes",
                        FactKind::Relation => "edges",
                        FactKind::CallSite => "call_sites",
                        FactKind::CallTarget => "call_site_targets",
                        FactKind::Facet => "annotations",
                        FactKind::Coverage => "analysis_coverage",
                        FactKind::Diagnostic => "index_diagnostics",
                        _ => p.from,
                    }
                } else {
                    p.from
                };
                let n: i64 = self.connection.query_row(
                    &format!("SELECT count(*) FROM {from} WHERE {sql}"),
                    rusqlite::params_from_iter(values),
                    |r| r.get(0),
                )?;
                self.charge(1, p.kind.name().len() as u64)?;
                counts.insert(p.kind.name().into(), n as u64);
            }
            Ok(counts)
        })()
        .map_err(codeana_contracts::read_error)
    }
    fn overview_groups(
        &self,
        f: &FactFilter,
        section: &str,
        direction: &str,
        relations: &[String],
    ) -> std::result::Result<Vec<OverviewGroup>, DomainError> {
        (|| -> Result<_> {
            let projection = projections(&FactFilter {
                kinds: vec![FactKind::Declaration],
                ..Default::default()
            })
            .remove(0);
            let (predicate, mut values) = self.predicate(&projection, f, "", None)?;
            let sql = if section == "dependencies" {
                let relation_sql = edge_predicate(relations, &mut values);
                let (near, far) = if direction == "in" {
                    ("e.target_id", "e.source_id")
                } else {
                    ("e.source_id", "e.target_id")
                };
                if direction == "both" {
                    // Each half of the UNION binds the same predicates independently.
                    values.extend(values.clone());
                    format!(
                        "SELECT package,target_package,relation,sum(count) FROM (\
                         SELECT coalesce(n.package,'') AS package,\
                         coalesce(t.package,'') AS target_package,e.relation,count(*) AS count \
                         FROM edges e JOIN nodes n ON n.id=e.source_id \
                         JOIN nodes t ON t.id=e.target_id \
                         WHERE {predicate}{relation_sql} GROUP BY n.package,t.package,e.relation \
                         UNION ALL SELECT coalesce(n.package,''),coalesce(t.package,''),\
                         e.relation,count(*) FROM edges e JOIN nodes n ON n.id=e.target_id \
                         JOIN nodes t ON t.id=e.source_id \
                         WHERE {predicate}{relation_sql} GROUP BY n.package,t.package,e.relation) \
                         GROUP BY package,target_package,relation \
                         ORDER BY package,target_package,relation LIMIT 10001"
                    )
                } else {
                    format!(
                        "SELECT coalesce(n.package,''),coalesce(t.package,''),e.relation,count(*) \
                         FROM edges e JOIN nodes n ON n.id={near} JOIN nodes t ON t.id={far} \
                         WHERE {predicate}{relation_sql} GROUP BY n.package,t.package,e.relation \
                         ORDER BY n.package,t.package,e.relation LIMIT 10001"
                    )
                }
            } else {
                let column = if section == "modules" {
                    "n.module"
                } else {
                    "coalesce(n.package,'')"
                };
                format!(
                    "SELECT {column},count(*) FROM nodes n WHERE {predicate} \
                     GROUP BY {column} ORDER BY {column} LIMIT 10001"
                )
            };
            let mut statement = self.connection.prepare_cached(&sql)?;
            statement.reset_status(rusqlite::StatementStatus::VmStep);
            let mut rows = statement.query(rusqlite::params_from_iter(values))?;
            let mut output = Vec::new();
            while let Some(row) = rows.next()? {
                self.charge_row(row)?;
                ensure!(
                    output.len() < 10000,
                    DomainError::new(ErrorCode::OverviewGroupBudget, "")
                );
                let group = if section == "dependencies" {
                    OverviewGroup {
                        package: Some(row.get(0)?),
                        target_package: Some(row.get(1)?),
                        relation: Some(relation(&row.get::<_, String>(2)?)),
                        count: u64::try_from(row.get::<_, i64>(3)?)
                            .context(DomainError::new(ErrorCode::InvalidOverviewCount, ""))?,
                        ..Default::default()
                    }
                } else {
                    let name = row.get::<_, String>(0)?;
                    OverviewGroup {
                        module: (section == "modules").then(|| name.clone()),
                        package: (section != "modules").then_some(name),
                        count: u64::try_from(row.get::<_, i64>(1)?)
                            .context(DomainError::new(ErrorCode::InvalidOverviewCount, ""))?,
                        ..Default::default()
                    }
                };
                output.push(group);
            }
            Ok(output)
        })()
        .map_err(codeana_contracts::read_error)
    }
}
impl DependencyReader for ReadContext {
    fn reverse_file_dependencies(
        &self,
        targets: &[FileKey],
        source_world: Option<&str>,
        after: &str,
        limit: usize,
    ) -> std::result::Result<Vec<FileDependency>, DomainError> {
        (||->Result<_>{
            ensure!(targets.len()<=500 && (1..=1024).contains(&limit), codeana_model::DomainError::new(codeana_model::ErrorCode::InvalidDependencyBatch, ""));
            if targets.is_empty(){return Ok(vec![]);}
            let paths:Vec<_>=targets.iter().map(|t|&t.path).collect();
            let sql=format!("SELECT source_file,depends_on_file,world,target_world FROM file_dependencies WHERE coalesce(source_file,'')<>'' AND depends_on_file IN({}) ORDER BY source_file,depends_on_file",vec!["?";paths.len()].join(","));
            let mut statement=self.connection.prepare(&sql)?;let mut rows=statement.query(rusqlite::params_from_iter(paths))?;let mut output=BTreeMap::new();
            while let Some(row)=rows.next()?{ self.charge_row(row)?;
                let source:String=row.get(0)?;let target:String=row.get(1)?;
                let world:String=row.get(2)?;let target_world:String=row.get(3)?;
                let source=self.revision.manifest.files.iter().find(|s|s.path==source && s.world==world).context(codeana_model::DomainError::new(codeana_model::ErrorCode::DependencySourceNotCaptured, ""))?;
                let target=self.revision.manifest.files.iter().find(|s|s.path==target && s.world==target_world).context(codeana_model::DomainError::new(codeana_model::ErrorCode::DependencyTargetNotCaptured, ""))?;
                if source_world.is_some_and(|w|w!=source.world) || !targets.iter().any(|k|k.path==target.path && k.world==target.world){continue;}
                let id=key("file-dependency",&[&source.world,&source.path,&target.world,&target.path]);
                if id.as_str()>after{output.insert(id.clone(),FileDependency{id,source_world:source.world.clone(),source_file:source.path.clone(),target_world:target.world.clone(),target_file:target.path.clone()});}
            }
            Ok(output.into_values().take(limit).collect())
        })().map_err(codeana_contracts::read_error)
    }
    fn unresolved_consumers(
        &self,
        targets: &[String],
        filter: &FactFilter,
        after: &str,
        limit: usize,
    ) -> std::result::Result<Vec<Fact>, DomainError> {
        (||->Result<_>{
            ensure!(targets.len()<=500 && (1..=1024).contains(&limit), codeana_model::DomainError::new(codeana_model::ErrorCode::InvalidDependencyBatch, ""));
            if targets.is_empty(){return Ok(vec![]);}
            let p=projections(&FactFilter{kinds:vec![FactKind::CallSite],..Default::default()}).remove(0);
            let(predicate,mut values)=self.predicate(&p,filter,after,None)?;
            values.push(serde_json::to_string(targets)?);values.push(limit.to_string());
            let sql=format!("SELECT c.*,{} AS display_id,{} AS display_parent,{} AS display_target,{} AS display_source,{} AS display_module,{} AS display_scope,{} AS display_name,{} AS display_relation,{} AS display_world,{} AS display_producer FROM {} WHERE {predicate} AND c.resolution_status='unresolved' AND c.syntax_target IN(SELECT value FROM json_each(?)) ORDER BY {} LIMIT ?",p.id,p.parent,p.target,p.source,p.module,p.scope,p.name,p.relation,p.world,p.producer,p.from,p.id);
            let mut statement=self.connection.prepare(&sql)?;let mut rows=statement.query(rusqlite::params_from_iter(values))?;let mut output=Vec::new();
            while let Some(row)=rows.next()?{ self.charge_row(row)?;output.push(self.display(&p,row,filter)?);}Ok(output)
        })().map_err(codeana_contracts::read_error)
    }
}

#[cfg(test)]
mod projection_tests {
    use super::*;
    #[test]
    fn fast_predicates_only_handle_canonical_calls_and_internal_targets() {
        let hash = "af01".repeat(16);
        assert_eq!(site_hash(&format!("call-site:{hash}")), Some(hash.as_str()));
        assert!(site_hash(&format!("call-site:{}", hash.to_uppercase())).is_none());
        assert!(site_hash(&format!("call-site:{hash}00")).is_none());
        assert!(site_hash(&format!("call-site:{}", "g".repeat(64))).is_none());
        let projections = projections(&FactFilter::default());
        for p in projections {
            if matches!(p.kind, FactKind::CallTarget | FactKind::Relation) {
                assert_ne!(p.target_column(&["inside".into()]), p.target);
                assert_eq!(
                    p.target_column(&["inside".into(), "external:X".into()]),
                    p.target
                );
            }
        }
    }

    #[test]
    fn physical_primary_keys_never_become_public_attributes() {
        let database = Connection::open_in_memory().unwrap();
        let attrs=database.query_row("SELECT 17 AS site_pk,23 AS owner_pk,'public-id' AS id,'{\"producer_extension\":{\"n\":7}}' AS metadata",[],|row| {
            Ok(attributes(row).unwrap())
        }).unwrap();
        assert!(!attrs.contains_key("site_pk"));
        assert!(!attrs.contains_key("owner_pk"));
        assert_eq!(attrs["id"], "public-id");
        assert_eq!(attrs["producer_extension"], json!({"n":7}));
        let physical = database
            .query_row(
                "SELECT 29 AS id,'annotation:hash:0' AS display_id",
                [],
                |row| Ok(attributes(row).unwrap()),
            )
            .unwrap();
        assert!(!physical.contains_key("id"));
        assert_eq!(physical["display_id"], "annotation:hash:0");
    }
}
