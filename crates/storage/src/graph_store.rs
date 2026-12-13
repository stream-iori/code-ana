//! Anatomist's typed staging, identity preparation and promotion, implemented in Rust.
use anyhow::{Context, Result, ensure};
use codeana_contracts::graph::{Row, Table, cell};
use rusqlite::{
    Connection, params, params_from_iter,
    types::{ToSqlOutput, ValueRef},
};
use sha2::{Digest, Sha256};

mod language_completion;
pub(crate) mod unit_aux;
pub(crate) mod unit_metadata;
pub(crate) mod unit_nodes;
use language_completion::resolve_reference;

mod inserts {
    include!("anatomist-inserts.rs");
}
mod hashes {
    include!("anatomist-hashes.rs");
}
pub const SCHEMA_VERSION: i64 = 22;
pub const SOURCE_SCHEMA_VERSION: i64 = codeana_model::GRAPH_SCHEMA_VERSION as i64;
pub const PAGE_SIZE: i64 = 4096;

pub fn initialize(db: &Connection) -> Result<()> {
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    ensure!(
        version == 0 || version == SCHEMA_VERSION,
        codeana_model::DomainError::new(
            codeana_model::ErrorCode::GraphSchemaRebuildRequired,
            format!("expected={SCHEMA_VERSION} actual={version}; rebuild in a new app home")
        )
    );
    if version == 0 {
        db.pragma_update(None, "page_size", PAGE_SIZE)?;
        db.execute_batch(include_str!("compact-schema.sql"))?;
        db.execute_batch(include_str!("live-index.sql"))?;
        db.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    }
    db.execute(
        "INSERT OR REPLACE INTO project_meta(key,value) VALUES('schema_version',?)",
        [SOURCE_SCHEMA_VERSION.to_string()],
    )?;
    Ok(())
}

pub(super) fn clear_facts(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
        DELETE FROM graph_comments;
        DELETE FROM graph_call_site_owners;
        DELETE FROM graph_nodes;
        DELETE FROM graph_file_cache;
        DELETE FROM graph_file_dependencies;
        DELETE FROM graph_symbol_dependencies;
        DELETE FROM graph_index_diagnostics;
        DELETE FROM graph_analysis_coverage;
        DELETE FROM graph_rust_analysis_dependencies;
        DELETE FROM graph_rust_source_states;
        DELETE FROM rust_strings;
        DELETE FROM annotation_meta_owners;
        DELETE FROM annotation_meta_sources;
        DELETE FROM annotation_meta_relations;
        DELETE FROM worlds WHERE world_pk<>0;
        DELETE FROM unit_project_meta;
        DELETE FROM unit_providers;
        DELETE FROM index_providers;
        DELETE FROM unit_catalog WHERE unit_pk<>0;
        DELETE FROM external_targets;
        DELETE FROM external_evidence_values;
        DELETE FROM metadata_values;
        DELETE FROM source_files;
        DELETE FROM project_meta;
    ",
    )?;
    Ok(())
}

/// Match StagedGraphStore's bulk index/FTS suspension. Unique constraints remain active.
pub fn suspend_bulk(db: &Connection) -> Result<Vec<String>> {
    let mut query=db.prepare("SELECT type,name,sql FROM sqlite_schema WHERE sql IS NOT NULL AND ((type='index' AND tbl_name IN ('graph_nodes','graph_edges','graph_call_site_owners','graph_call_sites','graph_call_site_targets','graph_annotations','annotation_meta_relations','graph_comments','graph_comment_links') AND upper(ltrim(sql)) NOT LIKE 'CREATE UNIQUE INDEX%') OR (type='trigger' AND tbl_name='graph_nodes' AND name IN ('nodes_ai','nodes_ad','nodes_au')) OR (type='trigger' AND tbl_name='graph_comments' AND name IN ('comments_ai','comments_ad','comments_au'))) ORDER BY CASE type WHEN 'index' THEN 0 ELSE 1 END,name")?;
    let structures = query
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(query);
    for (kind, name, _) in &structures {
        let kind = if kind == "trigger" {
            "TRIGGER"
        } else {
            "INDEX"
        };
        db.execute_batch(&format!(
            "DROP {kind} IF EXISTS \"{}\"",
            name.replace('"', "\"\"")
        ))?;
    }
    Ok(structures.into_iter().map(|(_, _, sql)| sql).collect())
}
pub fn restore_bulk(
    db: &Connection,
    structures: &[String],
    check: &dyn Fn() -> Result<()>,
) -> Result<()> {
    check()?;
    db.execute("INSERT INTO node_names(node_names) VALUES('rebuild')", [])?;
    db.execute(
        "INSERT INTO comment_terms(comment_terms) VALUES('rebuild')",
        [],
    )?;
    for sql in structures {
        check()?;
        db.execute_batch(sql)?;
    }
    Ok(())
}

pub fn initialize_stage(db: &Connection) -> Result<()> {
    db.execute_batch("PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF; PRAGMA temp_store=FILE; PRAGMA foreign_keys=OFF; PRAGMA cache_size=-65536;")?;
    db.execute_batch(include_str!("anatomist-stage.sql"))?;
    db.execute_batch(include_str!("unit-catalog.sql"))?;
    unit_nodes::initialize_stage(db)?;
    unit_aux::initialize_stage(db)?;
    db.execute_batch("CREATE TABLE stage_active_units(unit_pk INTEGER PRIMARY KEY);")?;
    db.execute_batch("CREATE TABLE stage_file_cache(provider_id TEXT,source_file TEXT,hash TEXT,schema_version INTEGER,node_count INTEGER,edge_count INTEGER,file_size INTEGER,contract_hash TEXT,world TEXT NOT NULL DEFAULT '',unit_pk INTEGER NOT NULL DEFAULT 0);
      CREATE TABLE stage_file_dependencies(source_provider_id TEXT,source_file TEXT,depends_on_provider_id TEXT,depends_on_file TEXT,world TEXT NOT NULL DEFAULT '',unit_pk INTEGER NOT NULL DEFAULT 0);
      CREATE TABLE stage_symbol_dependencies(target_key BLOB,source_file TEXT,world TEXT NOT NULL DEFAULT '',unit_pk INTEGER NOT NULL DEFAULT 0);
      CREATE TABLE stage_diagnostics(severity TEXT,code TEXT,phase TEXT,source_file TEXT,module TEXT,scope TEXT,symbol TEXT,language TEXT,provider_id TEXT,provider_reason TEXT,reason_code TEXT,sample_details TEXT,occurrence_count INTEGER,sample TEXT,world TEXT NOT NULL DEFAULT '',unit_pk INTEGER NOT NULL DEFAULT 0);
      CREATE TABLE stage_coverage(source_file TEXT,module TEXT,scope TEXT,language TEXT,provider_id TEXT,capability TEXT,status TEXT,occurrences INTEGER,groups_count INTEGER,codes TEXT,code_counts TEXT,details_truncated INTEGER,world TEXT NOT NULL DEFAULT '',unit_pk INTEGER NOT NULL DEFAULT 0);
      CREATE TABLE stage_providers(provider_id TEXT,language TEXT,provider_version TEXT,operations TEXT,limitations TEXT,profile_hash TEXT,unit_pk INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(unit_pk,provider_id));
      CREATE TABLE stage_meta(key TEXT,value TEXT,unit_pk INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(unit_pk,key));
      CREATE TABLE stage_rust_source_states(source_file TEXT,world TEXT,state TEXT,PRIMARY KEY(source_file,world));
      CREATE TABLE stage_rust_dependencies(source_file TEXT,world TEXT,kind TEXT,target_world TEXT,target_key TEXT);")?;
    db.execute_batch("CREATE TABLE stage_comments(id TEXT PRIMARY KEY,source_file TEXT NOT NULL,source_hash TEXT NOT NULL,module TEXT NOT NULL,scope TEXT NOT NULL,language TEXT NOT NULL,provider_id TEXT NOT NULL,producer_id TEXT NOT NULL,kind TEXT NOT NULL,byte_start INTEGER NOT NULL,byte_end INTEGER NOT NULL,begin_line INTEGER NOT NULL,begin_column INTEGER NOT NULL,end_line INTEGER NOT NULL,end_column INTEGER NOT NULL,body TEXT NOT NULL,body_map TEXT NOT NULL,rule_version TEXT NOT NULL,world TEXT NOT NULL DEFAULT '',terms TEXT NOT NULL DEFAULT '');
      CREATE TABLE stage_comment_links(comment_id TEXT NOT NULL,relation TEXT NOT NULL,declaration_id TEXT,source_file TEXT NOT NULL,module TEXT NOT NULL,scope TEXT NOT NULL,byte_start INTEGER NOT NULL,byte_end INTEGER NOT NULL,begin_line INTEGER NOT NULL,begin_column INTEGER NOT NULL,end_line INTEGER NOT NULL,end_column INTEGER NOT NULL,basis TEXT NOT NULL,rule_version TEXT NOT NULL,world TEXT NOT NULL DEFAULT '');")?;
    Ok(())
}

pub fn insert(db: &Connection, row: &Row) -> Result<()> {
    insert_with_world(db, row, &row.world)
}
pub fn insert_with_world(db: &Connection, row: &Row, world: &str) -> Result<()> {
    insert_owned_with_world(db, row, world, 0)
}
pub fn insert_owned_with_world(
    db: &Connection,
    row: &Row,
    world: &str,
    unit_pk: i64,
) -> Result<()> {
    let table = Table::try_from(row.table).context(codeana_model::DomainError::new(
        codeana_model::ErrorCode::GraphTableUnknown,
        "",
    ))?;
    let sql = match table {
        Table::Node => inserts::NODE_INSERT,
        Table::Edge => inserts::EDGE_INSERT,
        Table::Declaration => inserts::DECLARATION_INSERT,
        Table::Annotation => inserts::ANNOTATION_INSERT,
        Table::AnnotationMeta => inserts::ANNOTATION_META_INSERT,
        Table::UnresolvedCall => {
            "INSERT INTO stage_call_sites(source_ref,source_file,begin_line,begin_column,end_line,end_column,source_ordinal,syntax_target,receiver_static_type,call_kind,context,metadata,producer_id,source_module,source_scope,resolved_source,relation,language,provider_id,world,unit_pk) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,'CALLS','java','java-core',?,?)"
        }
        Table::FileCache => "INSERT INTO stage_file_cache VALUES(?,?,?,?,?,?,?,?,?,?)",
        Table::FileDependency => "INSERT INTO stage_file_dependencies VALUES(?,?,?,?,?,?)",
        Table::SymbolDependency => "INSERT INTO stage_symbol_dependencies VALUES(?,?,?,?)",
        Table::Diagnostic => {
            "INSERT INTO stage_diagnostics(severity,code,phase,source_file,module,scope,symbol,language,provider_id,provider_reason,reason_code,sample_details,occurrence_count,sample,world,unit_pk) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)"
        }
        Table::Coverage => {
            "INSERT INTO stage_coverage(source_file,module,scope,language,provider_id,capability,status,occurrences,groups_count,codes,code_counts,details_truncated,world,unit_pk) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)"
        }
        Table::Provider => "INSERT OR REPLACE INTO stage_providers VALUES(?,?,?,?,?,?,?)",
        Table::SourceState => {
            "INSERT OR REPLACE INTO stage_rust_source_states VALUES(?,?,json_remove(?,'$.dependencies'))"
        }
        Table::AnalysisDependency => "INSERT INTO stage_rust_dependencies VALUES(?,?,?,?,?)",
        Table::ProjectMeta => "INSERT OR REPLACE INTO stage_meta VALUES(?,?,?)",
        Table::Comment => {
            "INSERT INTO stage_comments(id,source_file,source_hash,module,scope,language,provider_id,producer_id,kind,byte_start,byte_end,begin_line,begin_column,end_line,end_column,body,body_map,rule_version,world) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)"
        }
        Table::CommentLink => {
            "INSERT INTO stage_comment_links(comment_id,relation,declaration_id,source_file,module,scope,byte_start,byte_end,begin_line,begin_column,end_line,end_column,basis,rule_version,world) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)"
        }
        Table::Unspecified => anyhow::bail!(codeana_model::DomainError::new(
            codeana_model::ErrorCode::GraphTableRequired,
            ""
        )),
    };
    let integer_columns: &[usize] = match table {
        Table::Node => &[14, 15, 16, 17, 18],
        Table::Edge => &[15, 18, 19, 20, 21, 22, 28, 29],
        Table::Declaration => &[19, 20, 21, 22, 25, 26, 27, 28],
        Table::Annotation => &[12, 13, 14, 15, 18],
        Table::UnresolvedCall => &[2, 3, 4, 5, 6],
        Table::FileCache => &[3, 4, 5, 6],
        Table::Diagnostic => &[12],
        Table::Coverage => &[7, 8, 11],
        Table::Comment => &[9, 10, 11, 12, 13, 14],
        Table::CommentLink => &[6, 7, 8, 9, 10, 11],
        _ => &[],
    };
    for (index, c) in row.cells.iter().enumerate() {
        if let Some(value) = &c.value {
            let valid = if integer_columns.contains(&index) {
                matches!(value, cell::Value::Integer(_))
            } else if table == Table::SymbolDependency && index == 0 {
                matches!(value, cell::Value::Blob(_))
            } else {
                matches!(value, cell::Value::Text(_))
            };
            ensure!(
                valid,
                codeana_model::DomainError::new(
                    codeana_model::ErrorCode::GraphColumnType,
                    format!("table={table:?} column={index}")
                )
            );
        }
    }
    let mut statement = db.prepare_cached(sql)?;
    let owns_world = codeana_graph_io::scope::source_columns(table).is_some()
        && !matches!(table, Table::SourceState | Table::AnalysisDependency);
    let owns_unit = matches!(
        table,
        Table::Diagnostic
            | Table::Coverage
            | Table::Provider
            | Table::ProjectMeta
            | Table::Edge
            | Table::Annotation
            | Table::UnresolvedCall
            | Table::AnnotationMeta
            | Table::FileCache
            | Table::FileDependency
            | Table::SymbolDependency
    );
    ensure!(
        statement.parameter_count()
            == row.cells.len() + usize::from(owns_world) + usize::from(owns_unit),
        codeana_model::DomainError::new(
            codeana_model::ErrorCode::GraphColumnCount,
            format!(
                "table={table:?} expected={} actual={}",
                statement.parameter_count(),
                row.cells.len()
            )
        )
    );
    let values = row.cells.iter().map(|c| match &c.value {
        None => ValueRef::Null,
        Some(cell::Value::Text(s)) => ValueRef::Text(s.as_bytes()),
        Some(cell::Value::Integer(n)) => ValueRef::Integer(*n),
        Some(cell::Value::Blob(b)) => ValueRef::Blob(b),
    });
    statement.execute(params_from_iter(
        values.chain(owns_world.then_some(ValueRef::Text(world.as_bytes())))
            .chain(owns_unit.then_some(ValueRef::Integer(unit_pk)))
            .map(ToSqlOutput::Borrowed),
    )).map_err(|error| {
        if matches!(&error, rusqlite::Error::SqliteFailure(_, Some(message)) if message == "NODE_WORLD_OWNERSHIP_CONFLICT") {
            anyhow::anyhow!(codeana_model::DomainError::new(codeana_model::ErrorCode::GraphWorldOwnershipConflict, "node ID belongs to another world"))
        } else { error.into() }
    })?;
    unit_nodes::observe(db, row, world, unit_pk)?;
    Ok(())
}

pub fn resolve(db: &Connection) -> Result<u64> {
    // The typed evidence uses the existing EDGE producer extension. Move it to
    // its target before grouping call sites or interning ordinary edge metadata.
    db.execute_batch("UPDATE stage_edges
      SET external_evidence=json_extract(metadata,'$.external_target_evidence'),
          metadata=NULLIF(json_remove(metadata,'$.external_target_evidence'),'{}')
      WHERE CASE WHEN json_valid(metadata) THEN json_type(metadata,'$.external_target_evidence')='object' ELSE 0 END;")?;
    unit_nodes::validate_definitions(db)?;
    unit_nodes::validate_references(db)?;
    resolve_reference(db, "stage_edges", "resolved_source", "source_ref", "1=1")?;
    resolve_reference(
        db,
        "stage_call_sites",
        "resolved_source",
        "source_ref",
        "1=1",
    )?;
    // UNRESOLVED_CALL has no language columns; its verified source owns them.
    db.execute_batch("UPDATE stage_call_sites SET language=(SELECT n.language FROM stage_nodes n WHERE n.id=resolved_source),provider_id=(SELECT n.provider_id FROM stage_nodes n WHERE n.id=resolved_source) WHERE resolved_source IS NOT NULL;")?;
    resolve_reference(
        db,
        "stage_edges",
        "resolved_target",
        "target_ref",
        "is_external=0",
    )?;
    resolve_reference(
        db,
        "stage_edges",
        "resolved_target",
        "external_target_fqn",
        "is_external=1",
    )?;
    db.execute_batch("UPDATE stage_edges SET fact_hash=NULL,external_target_fqn=NULL,is_external=0,resolution=CASE WHEN relation='CALLS' AND confidence='INFERRED' THEN NULL ELSE resolution END WHERE is_external=1 AND resolved_target IS NOT NULL;
      UPDATE stage_edges SET fact_hash=NULL,external_target_fqn=target_ref,external_target_symbol=target_ref,external_target_language=language,external_target_provider_id=provider_id,resolution='source_fallback',target_ref=NULL,is_external=1,confidence='AMBIGUOUS' WHERE is_external=0 AND resolved_target IS NULL AND target_ref IS NOT NULL AND target_is_key=0;")?;
    language_completion::resolve_external(db)?;
    db.execute_batch(
        "UPDATE stage_edges SET external_evidence=NULL
      WHERE external_target_fqn IS NULL AND external_evidence IS NOT NULL;",
    )?;
    resolve_reference(db, "stage_annotations", "resolved_node", "node_ref", "1=1")?;
    unit_nodes::validate_references(db)?;
    db.execute_batch("UPDATE stage_edges SET source_file=(SELECT n.source_file FROM stage_nodes n WHERE n.id=stage_edges.resolved_source) WHERE source_file IS NULL AND resolved_source IS NOT NULL;
      UPDATE stage_annotations SET source_file=(SELECT n.source_file FROM stage_nodes n WHERE n.id=stage_annotations.resolved_node) WHERE source_file IS NULL AND resolved_node IS NOT NULL;")?;
    let mut dropped = 0;
    for sql in [
        "DELETE FROM stage_edges WHERE resolved_source IS NULL OR (is_external=0 AND resolved_target IS NULL)",
        "DELETE FROM stage_annotations WHERE resolved_node IS NULL",
        "DELETE FROM stage_call_sites WHERE resolved_source IS NULL",
    ] {
        dropped += db.execute(sql, [])? as u64;
    }
    Ok(dropped)
}

pub fn normalize_external_evidence(
    db: &Connection,
    context: Option<&codeana_model::GraphStagingContext>,
    check: &dyn Fn() -> Result<()>,
) -> Result<()> {
    use codeana_model::{ExternalOriginKind, ExternalTargetEvidence};
    db.execute_batch(
        "CREATE TEMP TABLE stage_evidence(input TEXT,world TEXT,unit_pk INTEGER,
      value TEXT NOT NULL,PRIMARY KEY(input,world,unit_pk)) WITHOUT ROWID;",
    )?;
    {
        let mut query = db.prepare("SELECT DISTINCT e.external_evidence,e.world,e.unit_pk,coalesce(u.unit_id,'')
          FROM stage_edges e LEFT JOIN unit_catalog u USING(unit_pk) WHERE e.external_evidence IS NOT NULL")?;
        let mut rows = query.query([])?;
        let mut insert = db.prepare("INSERT INTO stage_evidence VALUES(?,?,?,?)")?;
        while let Some(row) = rows.next()? {
            check()?;
            let input: String = row.get(0)?;
            let world: String = row.get(1)?;
            let unit_pk: i64 = row.get(2)?;
            let unit_id: String = row.get(3)?;
            let mut evidence: ExternalTargetEvidence = serde_json::from_str(&input)?;
            let origin = &mut evidence.target_origin;
            if let Some(sha) = origin.sha256.as_ref() {
                ensure!(
                    sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
                    "GRAPH_EXTERNAL_ARTIFACT_DIGEST"
                );
                if origin.kind == ExternalOriginKind::Jar && origin.identity.is_none() {
                    origin.identity = context.and_then(|context| {
                        context
                            .java_coordinates
                            .get(&(unit_id, world.clone(), sha.clone()))
                            .cloned()
                    });
                }
            }
            insert.execute(params![
                input,
                world,
                unit_pk,
                serde_json::to_string(&evidence)?
            ])?;
        }
    }
    db.execute_batch(
        "UPDATE stage_edges AS e SET external_evidence=(
      SELECT v.value FROM stage_evidence v WHERE v.input=e.external_evidence
      AND v.world=e.world AND v.unit_pk=e.unit_pk) WHERE external_evidence IS NOT NULL;
      DROP TABLE stage_evidence;",
    )?;
    Ok(())
}

/// Java String.length() counts UTF-16 units, not UTF-8 bytes or Unicode scalars.
pub fn stable_hash(values: &[String], bytes: usize) -> Vec<u8> {
    let mut canonical = String::new();
    for value in values {
        canonical.push_str(&format!("{}:{value};", value.encode_utf16().count()));
    }
    Sha256::digest(canonical.as_bytes())[..bytes].to_vec()
}
fn hash_rows(
    db: &Connection,
    table: &str,
    sql: &str,
    check: &dyn Fn() -> Result<()>,
) -> Result<()> {
    let mut cursor = 0i64;
    let mut select = db.prepare(sql)?;
    let mut update = db.prepare(&format!("UPDATE {table} SET fact_hash=? WHERE seq=?"))?;
    loop {
        check()?;
        let columns = select.column_count();
        let mut rows = select.query(params![cursor, 2048])?;
        let mut batch = Vec::new();
        while let Some(row) = rows.next()? {
            let seq: i64 = row.get(0)?;
            let values = (1..columns)
                .map(|i| {
                    Ok(match row.get_ref(i)? {
                        ValueRef::Null => String::new(),
                        ValueRef::Text(s) => std::str::from_utf8(s)?.to_owned(),
                        ValueRef::Integer(n) => n.to_string(),
                        ValueRef::Real(n) => n.to_string(),
                        ValueRef::Blob(_) => anyhow::bail!(codeana_model::DomainError::new(
                            codeana_model::ErrorCode::GraphCanonicalBlobUnexpected,
                            ""
                        )),
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            batch.push((seq, stable_hash(&values, 16)));
            cursor = seq;
        }
        drop(rows);
        if batch.is_empty() {
            break;
        }
        for (seq, hash) in batch {
            update.execute(params![hash, seq])?;
        }
    }
    Ok(())
}
pub fn prepare_identities(db: &Connection, check: &dyn Fn() -> Result<()>) -> Result<()> {
    ensure!(!db.prepare("SELECT d.symbol_id FROM stage_declarations d LEFT JOIN stage_nodes n ON n.provider_id=d.provider_id AND n.symbol_id=d.symbol_id AND n.module=d.module AND n.scope=d.scope AND n.source_file=d.source_file AND n.producer_id=d.producer_id AND n.world=d.world GROUP BY d.seq HAVING count(n.id)<>1 LIMIT 1")?.exists([])?, codeana_model::DomainError::new(codeana_model::ErrorCode::DeclarationNodeMissing, ""));
    hash_rows(db, "stage_nodes", hashes::NODE_HASH, check)?;
    hash_rows(db, "stage_edges", hashes::EDGE_HASH, check)?;
    hash_rows(db, "stage_annotations", hashes::ANNOTATION_HASH, check)?;
    for (table, predicate) in [
        ("stage_edges", "relation<>'CALLS' AND fact_hash IS NOT NULL"),
        ("stage_annotations", "fact_hash IS NOT NULL"),
    ] {
        check()?;
        // Reuse is staged before fresh rows. Arrival order and private primary keys
        // must not change which logical unit owns a duplicate public occurrence.
        db.execute_batch(&format!("WITH unit_order AS(SELECT unit_pk,row_number() OVER(ORDER BY backend,unit_id) AS logical_order FROM unit_catalog), ranked AS(SELECT s.seq,row_number() OVER(PARTITION BY producer_id,coalesce(source_file,''),world,fact_hash ORDER BY u.logical_order,s.seq)-1 AS ordinal FROM {table} s JOIN unit_order u ON u.unit_pk=s.unit_pk WHERE {predicate}) UPDATE {table} SET fact_ordinal=(SELECT ordinal FROM ranked WHERE ranked.seq={table}.seq) WHERE {predicate}"))?;
    }
    db.execute_batch("CREATE INDEX stage_edges_fact ON stage_edges(fact_hash,fact_ordinal) WHERE relation<>'CALLS'; CREATE INDEX stage_annotations_fact ON stage_annotations(fact_hash,fact_ordinal);")?;
    Ok(())
}

pub(super) fn identity_error(error: rusqlite::Error) -> anyhow::Error {
    if matches!(&error, rusqlite::Error::SqliteFailure(_, Some(message)) if message.contains("graph_edges.fact_hash") || message.contains("graph_annotations.fact_hash") || message.contains("graph_call_sites.stable_hash"))
    {
        anyhow::anyhow!(codeana_model::DomainError::new(
            codeana_model::ErrorCode::GraphWorldOwnershipConflict,
            "public identity collision"
        ))
    } else {
        error.into()
    }
}
pub fn promote(db: &Connection) -> Result<()> {
    promote_graph(db, false)
}
pub fn promote_graph(db: &Connection, full: bool) -> Result<()> {
    // The staging and wire formats keep their textual identities. Seed the dictionary
    // before bulk inserts, including world-only owners and dependency targets.
    db.execute_batch(
        "INSERT OR IGNORE INTO worlds(value)
        SELECT world FROM staged.stage_manifest
        UNION SELECT world FROM staged.stage_unit_inputs
        UNION SELECT world FROM staged.stage_nodes
        UNION SELECT world FROM staged.stage_edges
        UNION SELECT world FROM staged.stage_call_sites
        UNION SELECT world FROM staged.stage_annotations
        UNION SELECT world FROM staged.stage_comments
        UNION SELECT world FROM staged.stage_coverage
        UNION SELECT world FROM staged.stage_diagnostics
        UNION SELECT world FROM staged.stage_file_cache
        UNION SELECT world FROM staged.stage_file_dependencies
        UNION SELECT world FROM staged.stage_symbol_dependencies;",
    )?;
    let sql = if full {
        ensure!(!db.prepare("SELECT 1 FROM staged.stage_edges WHERE relation <> 'CALLS'
              AND NOT ((coalesce(is_external,0)=0 AND resolved_target IS NOT NULL AND external_target_fqn IS NULL)
                    OR (is_external=1 AND resolved_target IS NULL AND external_target_fqn IS NOT NULL))
              LIMIT 1")?.exists([])?, "GRAPH_TARGET_SHAPE");
        include_str!("full-graph-promotion.sql")
    } else {
        include_str!("anatomist-promote.sql")
    };
    db.execute_batch(sql).map_err(identity_error)?;
    unit_nodes::promote(db, full)?;
    unit_aux::promote(db)?;
    db.execute_batch(
        "      INSERT INTO rust_source_states SELECT * FROM staged.stage_rust_source_states;
      INSERT INTO rust_analysis_dependencies SELECT * FROM staged.stage_rust_dependencies;",
    )?;
    unit_metadata::promote(db)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rust_metadata_is_normalized_and_old_schema_requires_a_new_home() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.pragma_update(None, "user_version", 8)?;
        assert!(
            initialize(&db)
                .unwrap_err()
                .to_string()
                .contains("rebuild in a new app home")
        );
        assert_eq!(
            db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?,
            8
        );
        db.pragma_update(None, "user_version", 9)?;
        assert!(
            initialize(&db)
                .unwrap_err()
                .to_string()
                .contains("rebuild in a new app home")
        );
        db.pragma_update(None, "user_version", 21)?;
        assert!(
            initialize(&db)
                .unwrap_err()
                .to_string()
                .contains("rebuild in a new app home")
        );
        assert_eq!(
            db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?,
            21
        );
        db.pragma_update(None, "user_version", 16)?;
        assert!(
            initialize(&db)
                .unwrap_err()
                .to_string()
                .contains("rebuild in a new app home")
        );
        assert_eq!(
            db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?,
            16
        );
        db.pragma_update(None, "user_version", 0)?;
        initialize(&db)?;
        db.execute_batch("PRAGMA foreign_keys=ON")?;
        for world in ["one", "two"] {
            let text=serde_json::json!({"file":"src/lib.rs","world":world,"source_hash":"source","interface_hash":"interface","names":["name"],"dependencies":[{"kind":"lookup","world":"dependency","key":"missing"}]}).to_string();
            db.execute(
                "INSERT INTO rust_source_states VALUES(?,?,?)",
                params!["src/lib.rs", world, text],
            )?;
            for kind in ["file", "symbol", "lookup", "macro", "impl_set"] {
                db.execute(
                    "INSERT INTO rust_analysis_dependencies VALUES(?,?,?,?,?)",
                    params!["src/lib.rs", world, kind, "dependency", "missing"],
                )?;
            }
        }
        assert_eq!(
            db.query_row("SELECT count(*) FROM rust_analysis_dependencies", [], |r| r
                .get::<_, i64>(0))?,
            10
        );
        assert_eq!(db.query_row("SELECT count(*) FROM rust_source_states WHERE json_type(state,'$.dependencies') IS NOT NULL",[],|r|r.get::<_,i64>(0))?,0);
        assert_eq!(
            db.query_row("SELECT count(*) FROM rust_strings", [], |r| r
                .get::<_, i64>(0))?,
            4
        );
        db.execute("DELETE FROM rust_source_states WHERE world='one'", [])?;
        assert_eq!(
            db.query_row("SELECT count(*) FROM rust_analysis_dependencies", [], |r| r
                .get::<_, i64>(0))?,
            5
        );
        assert!(db.execute("INSERT INTO rust_analysis_dependencies VALUES('missing','two','lookup','dependency','missing')",[]).is_err());
        Ok(())
    }
    #[test]
    fn upstream_layout_and_utf16_hash_are_preserved() -> Result<()> {
        let db = Connection::open_in_memory()?;
        initialize(&db)?;
        assert_eq!(
            db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?,
            SCHEMA_VERSION
        );
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM sqlite_master WHERE name='facts'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            0
        );
        let stage = Connection::open_in_memory()?;
        initialize_stage(&stage)?;
        let expected = Sha256::digest("2:😀;0:;".as_bytes());
        assert_eq!(stable_hash(&["😀".into(), "".into()], 16), expected[..16]);
        assert!(
            insert(
                &stage,
                &Row {
                    world: String::new(),
                    table: Table::Node as i32,
                    cells: vec![]
                }
            )
            .is_err()
        );
        Ok(())
    }
}
