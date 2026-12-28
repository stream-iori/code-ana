use super::{Row, StagedSummary};
use anyhow::{Context, Result, ensure};
use codeana_model::{DomainError, ErrorCode, Evidence, FactKind, SourceUnit, safe_path};
use rusqlite::{Connection, OptionalExtension};
use std::collections::{BTreeMap, BTreeSet};

pub(in crate::staged) fn verify_candidate(
    db: &Connection,
    check: &dyn Fn() -> Result<()>,
) -> Result<StagedSummary> {
    check()?;
    let integrity: String = db.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    ensure!(
        integrity == "ok",
        codeana_model::DomainError::new(codeana_model::ErrorCode::CorruptCandidate, "")
    );
    ensure!(
        !db.prepare("PRAGMA foreign_key_check")?.exists([])?,
        codeana_model::DomainError::new(codeana_model::ErrorCode::GraphForeignKeyCheck, "")
    );
    ensure!(
        !db.prepare(
            "SELECT 1 FROM graph_call_site_owners o JOIN graph_nodes n ON n.node_pk=o.caller_id
            WHERE o.world<>n.world OR o.source_file<>n.source_file OR NOT EXISTS
            (SELECT 1 FROM node_units u WHERE u.node_pk=n.node_pk AND u.unit_pk=o.unit_pk) LIMIT 1"
        )?
        .exists([])?,
        DomainError::new(ErrorCode::GraphWorldOwnershipConflict, "call_site_owner")
    );
    db.execute(
        "INSERT INTO node_names(node_names) VALUES('integrity-check')",
        [],
    )?;
    db.execute(
        "INSERT INTO comment_terms(comment_terms,rank) VALUES('integrity-check',1)",
        [],
    )?;
    let mut summary = StagedSummary {
        evidence: Evidence::complete(),
        ..Default::default()
    };
    for table in [
        "nodes",
        "edges",
        "call_sites",
        "call_site_targets",
        "annotations",
        "annotation_meta_owned",
        "comments",
        "comment_links",
    ] {
        let physical = if table == "annotation_meta_owned" {
            "annotation_meta_owners".to_owned()
        } else {
            format!("graph_{table}")
        };
        let count: i64 = db.query_row(&format!("SELECT count(*) FROM {physical}"), [], |r| {
            r.get(0)
        })?;
        summary.counts.insert(table.into(), count as u64);
        summary.fact_count += count as u64;
    }
    let counts = crate::graph_query::overview_counts(db, &summary.counts)?;
    db.execute(
        "INSERT OR REPLACE INTO project_meta VALUES('codeana.overview_counts',?)",
        [serde_json::to_string(&counts)?],
    )?;
    let incomplete: i64 = db.query_row(
        "SELECT count(DISTINCT source_file) FROM analysis_coverage WHERE status<>'complete' AND coalesce(source_file,'') NOT IN ('','*')",
        [],
        |r| r.get(0),
    )?;
    if incomplete > 0 {
        summary.evidence.semantic = false;
        summary
            .evidence
            .reasons
            .push(format!("coverage:partial_files:{incomplete}"));
    }
    let incomplete_contexts: i64 = db.query_row(
        "SELECT count(*) FROM (SELECT DISTINCT module,scope,language,provider_id,world FROM analysis_coverage WHERE status<>'complete' AND coalesce(source_file,'') IN ('','*'))",
        [], |r| r.get(0))?;
    if incomplete_contexts > 0 {
        summary.evidence.semantic = false;
        summary
            .evidence
            .reasons
            .push(format!("coverage:partial_contexts:{incomplete_contexts}"));
    }
    summary.analysis_mode = db
        .query_row(
            "SELECT value FROM project_meta WHERE key='analysis_mode'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    summary.classpath_status = db
        .query_row(
            "SELECT value FROM project_meta WHERE key='classpath_status'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let fallback: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM project_meta WHERE key='dependency_mode' AND value='source_only_fallback')", [], |r| r.get(0))?;
    let partial = summary.classpath_status.as_deref() == Some("partial");
    if fallback || partial {
        summary.evidence.semantic = false;
        summary.evidence.reasons.push(
            if partial {
                "CLASSPATH_PARTIAL"
            } else {
                "CLASSPATH_UNAVAILABLE"
            }
            .into(),
        );
    }
    summary.diagnostic_rows = counts[FactKind::Diagnostic.name()];
    if summary.diagnostic_rows == 0 {
        return Ok(summary);
    }
    summary.diagnostic_total = db.query_row(
        "SELECT coalesce(sum(occurrence_count),0) FROM graph_index_diagnostics",
        [],
        |r| r.get::<_, i64>(0),
    )? as u64;
    summary.diagnostic_groups = db
        .prepare("SELECT code,sum(occurrence_count) FROM graph_index_diagnostics GROUP BY code ORDER BY sum(occurrence_count) DESC,code LIMIT 20")?
        .query_map([], |r| { Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64)) })?
        .collect::<rusqlite::Result<_>>()?;
    let group_count = db.query_row(
        "SELECT count(DISTINCT code) FROM graph_index_diagnostics",
        [],
        |r| r.get::<_, i64>(0),
    )? as u64;
    summary.diagnostic_groups_omitted = group_count.saturating_sub(20);
    Ok(summary)
}

pub(super) fn validate_record<'a>(
    row: &Row,
    sources: &BTreeMap<(&str, &str), &'a SourceUnit>,
    replaced: &BTreeSet<(&str, &str)>,
    delta: bool,
) -> Result<Option<&'a SourceUnit>> {
    use codeana_contracts::graph::{Table, cell};
    let table = Table::try_from(row.table).context(codeana_model::DomainError::new(
        codeana_model::ErrorCode::GraphTableUnknown,
        "",
    ))?;
    let text = |index: usize| -> Result<Option<&str>> {
        match row.cells.get(index).and_then(|c| c.value.as_ref()) {
            None => Ok(None),
            Some(cell::Value::Text(v)) => Ok(Some(v)),
            _ => anyhow::bail!(codeana_model::DomainError::new(
                codeana_model::ErrorCode::GraphTextColumn,
                format!("{table:?}:{index}")
            )),
        }
    };
    let mut captured_source = None;
    let columns = codeana_graph_io::scope::source_columns(table).map(|c| (c.source, c.identity));
    if let Some((source, identity)) = columns
        && let Some(path) = text(source)?.filter(|p| !p.is_empty() && *p != "*")
    {
        ensure!(
            safe_path(path),
            codeana_model::DomainError::new(codeana_model::ErrorCode::GraphSourceUnsafe, "")
        );
        let wanted = identity
            .map(|(module, scope)| -> Result<_> { Ok((text(module)?, text(scope)?)) })
            .transpose()?;
        let module_matches = |module: &str, unit: &SourceUnit| {
            module == unit.module
                || unit.module.is_empty() && unit.language.is_empty()
                || module == "*" && matches!(table, Table::Diagnostic | Table::Coverage)
        };
        let scope_matches = |scope: &str, unit: &SourceUnit| {
            scope == unit.scope
                || scope == "*" && matches!(table, Table::Diagnostic | Table::Coverage)
                || unit.scope == "RESOURCE" && matches!(scope, "MAIN" | "TEST")
        };
        let unit = sources
            .get(&(path, row.world.as_str()))
            .copied()
            .or_else(|| {
                if row.world.is_empty() {
                    let mut candidates = sources
                        .range((path, "")..)
                        .take_while(|((p, _), _)| *p == path)
                        .map(|(_, unit)| *unit);
                    let first = candidates.next()?;
                    // Java's existing wire rows may omit world. Match their
                    // explicit owner rather than an arbitrary source at this path.
                    // If no owner matches, keep the established precise error below.
                    let mut matching_module = None;
                    for unit in std::iter::once(first).chain(candidates) {
                        let (module, scope) = wanted.unwrap_or((None, None));
                        if module.is_none_or(|m| module_matches(m, unit)) {
                            matching_module.get_or_insert(unit);
                            if scope.is_none_or(|s| scope_matches(s, unit)) {
                                return Some(unit);
                            }
                        }
                    }
                    matching_module.or(Some(first))
                } else {
                    None
                }
            })
            .context(codeana_model::DomainError::new(
                codeana_model::ErrorCode::GraphSourceNotCaptured,
                "",
            ))?;
        if let Some((module, scope)) = identity {
            if let Some(module) = text(module)? {
                ensure!(
                    module_matches(module, unit),
                    codeana_model::DomainError::new(
                        codeana_model::ErrorCode::GraphModuleMismatch,
                        format!(
                            "table={table:?} path={path} expected={} actual={module}",
                            unit.module
                        )
                    )
                );
            }
            // Resource records inherit the owning compilation scope.
            if let Some(scope) = text(scope)? {
                ensure!(
                    scope_matches(scope, unit),
                    codeana_model::DomainError::new(
                        codeana_model::ErrorCode::GraphScopeMismatch,
                        ""
                    )
                );
            }
        }
        if row.world.is_empty() {
            let compatible = sources
                .range((path, "")..)
                .take_while(|((p, _), _)| *p == path)
                .filter(|(_, s)| {
                    wanted.is_none_or(|(module, scope)| {
                        module.is_none_or(|m| module_matches(m, s))
                            && scope.is_none_or(|sc| scope_matches(sc, s))
                    })
                })
                .count();
            ensure!(
                compatible == 1,
                DomainError::new(ErrorCode::GraphSourceWorldRequired, path)
            );
        }
        if matches!(table, Table::SourceState | Table::AnalysisDependency) {
            ensure!(
                unit.language == "rust" && text(1)? == Some(unit.world.as_str()),
                DomainError::new(
                    ErrorCode::GraphSourceWorldRequired,
                    "Rust state/dependency owner mismatch"
                )
            );
        }
        captured_source = Some(unit);
        if delta {
            ensure!(
                replaced.contains(&(path, unit.world.as_str())),
                codeana_model::DomainError::new(
                    codeana_model::ErrorCode::GraphSourceNotReplaced,
                    ""
                )
            );
        }
    }
    if table == Table::ProjectMeta
        && let Some(key) = text(0)?
    {
        ensure!(
            !matches!(
                key,
                "schema_version"
                    | "codeana.revision"
                    | "codeana.profile"
                    | "codeana.comment_tokenizer"
                    | "codeana.overview_counts"
            ),
            codeana_model::DomainError::new(codeana_model::ErrorCode::GraphMetaReserved, "")
        );
    }
    Ok(captured_source)
}
