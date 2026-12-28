use super::{graph_calls, graph_store, rebuild_dependencies, rebuild_wiring, replace_affected};
use anyhow::Result;
use codeana_model::{AnalysisHeader, AnalysisMode, Revision};
use rusqlite::Connection;
use std::collections::BTreeSet;

pub(in crate::staged) fn promote_staged(
    db: &Connection,
    revision: &Revision,
    header: &AnalysisHeader,
    dropped: u64,
    check: &dyn Fn() -> Result<()>,
) -> Result<()> {
    let incremental = header.mode == AnalysisMode::Delta;
    let affected = if incremental {
        Some(
            header
                .replacements
                .iter()
                .map(|o| o.id.clone())
                .collect::<BTreeSet<_>>(),
        )
    } else {
        None
    };
    let structures = if !incremental {
        graph_store::suspend_bulk(db)?
    } else {
        Vec::new()
    };
    if incremental {
        replace_affected(db, &header.replacements)?;
    } else {
        graph_store::clear_facts(db)?;
    }
    db.execute_batch("INSERT OR IGNORE INTO unit_catalog SELECT * FROM staged.unit_catalog;")?;
    graph_store::unit_metadata::replace_active(db)?;
    use codeana_contracts::diagnostics::measure;
    measure("promotion_graph", || {
        graph_store::promote_graph(db, !incremental)
    })?;
    measure("promotion_comments_fts", || {
        crate::graph_comments::promote(db, &revision.manifest, check)
    })?;
    db.execute(
        "INSERT OR REPLACE INTO project_meta VALUES('schema_version',?)",
        [graph_store::SOURCE_SCHEMA_VERSION.to_string()],
    )?;
    measure("promotion_call_sites", || {
        graph_calls::rebuild(db, affected.as_ref(), check)
    })?;
    measure("promotion_wiring", || rebuild_wiring(db, check))?;
    if !incremental {
        measure("promotion_rebuild_indexes", || {
            graph_store::restore_bulk(db, &structures, check)
        })?;
    }
    measure("promotion_dependencies", || rebuild_dependencies(db, check))?;
    measure("promotion_navigation", || {
        crate::navigation::rebuild(db, check)
    })?;
    measure("promotion_compact", || {
        crate::graph_compact::seal(db, check)
    })?;
    db.execute(
        "INSERT OR REPLACE INTO project_meta VALUES('codeana.revision',?)",
        [&revision.id],
    )?;
    db.execute(
        "INSERT OR REPLACE INTO project_meta VALUES('codeana.profile',?)",
        [&revision.profile],
    )?;
    db.execute(
        "INSERT OR REPLACE INTO project_meta VALUES('codeana.dropped_dangling',?)",
        [dropped.to_string()],
    )?;
    Ok(())
}
