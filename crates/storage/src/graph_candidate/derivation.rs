use super::{Digest, graph_store};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

pub(super) fn rebuild_dependencies(db: &Connection, check: &dyn Fn() -> Result<()>) -> Result<()> {
    check()?;
    db.execute_batch("
        CREATE TEMP TABLE wanted_file_dependencies(
            unit_pk INTEGER, host_derived INTEGER, source_provider_id TEXT, source_file INTEGER,
            depends_on_provider_id TEXT, depends_on_file INTEGER, world INTEGER, target_world INTEGER,
            PRIMARY KEY(unit_pk,source_provider_id,source_file,depends_on_provider_id,depends_on_file,world,target_world)
        ) WITHOUT ROWID;
        CREATE TEMP TABLE wanted_symbol_dependencies(
            host_derived INTEGER,unit_pk INTEGER,target_key BLOB,source_file INTEGER,world INTEGER,
            PRIMARY KEY(unit_pk,target_key,source_file,world)
        ) WITHOUT ROWID;
    ")?;
    db.execute_batch(&include_str!("../anatomist-dependencies.sql").replace(
        "__VISIBLE_TARGET__",
        &graph_store::unit_nodes::visible_persisted("tn", "g.unit_pk"),
    ))?;
    let mut statement = db.prepare(
        &include_str!("../anatomist-symbol-dependencies.sql").replace(
            "__VISIBLE_TARGET__",
            &graph_store::unit_nodes::visible_persisted("tn", "g.unit_pk"),
        ),
    )?;
    let mut rows = statement.query([])?;
    let mut insert =
        db.prepare_cached("INSERT OR IGNORE INTO wanted_symbol_dependencies VALUES(1,?,?,?,?)")?;
    let mut count = 0usize;
    while let Some(row) = rows.next()? {
        if count.is_multiple_of(2048) {
            check()?;
        }
        count += 1;
        let key = sha2::Sha256::digest(row.get_ref(1)?.as_str()?.as_bytes());
        insert.execute(params![
            row.get::<_, i64>(0)?,
            &key[..8],
            row.get::<_, i64>(2)?,
            row.get::<_, i64>(3)?
        ])?;
    }
    db.execute_batch("
        DELETE FROM graph_file_dependencies AS d WHERE host_derived=1 AND NOT EXISTS(
            SELECT 1 FROM wanted_file_dependencies w WHERE
            (w.unit_pk,w.source_provider_id,w.source_file,w.depends_on_provider_id,w.depends_on_file,w.world,w.target_world)=
            (d.unit_pk,d.source_provider_id,d.source_file,d.depends_on_provider_id,d.depends_on_file,d.world,d.target_world));
        INSERT OR IGNORE INTO graph_file_dependencies(unit_pk,host_derived,source_provider_id,source_file,depends_on_provider_id,depends_on_file,world,target_world)
            SELECT * FROM wanted_file_dependencies;
        DELETE FROM graph_symbol_dependencies AS d WHERE host_derived=1 AND NOT EXISTS(
            SELECT 1 FROM wanted_symbol_dependencies w
            WHERE (w.unit_pk,w.target_key,w.source_file,w.world)=(d.unit_pk,d.target_key,d.source_file,d.world));
        INSERT OR IGNORE INTO graph_symbol_dependencies SELECT * FROM wanted_symbol_dependencies;
    ")?;
    Ok(())
}

pub(super) fn rebuild_wiring(db: &Connection, check: &dyn Fn() -> Result<()>) -> Result<()> {
    db.execute_batch(
        "CREATE TEMP TABLE wanted_wires(id INTEGER PRIMARY KEY);
         CREATE TEMP TABLE wiring_implementations(
            target_pk INTEGER NOT NULL, source_pk INTEGER NOT NULL,
            PRIMARY KEY(target_pk, source_pk)
         ) WITHOUT ROWID;
         INSERT OR IGNORE INTO wiring_implementations
         SELECT target_id,source_id FROM graph_edges
         WHERE relation='IMPLEMENTS' AND language='java' AND is_external=0
           AND target_id IS NOT NULL;",
    )?;
    let visible = graph_store::unit_nodes::visible_persisted("n", "?2");
    let mut implementations = db.prepare(&format!(
        "SELECT p.id FROM wiring_implementations w
         JOIN graph_nodes p ON p.node_pk=w.source_pk JOIN nodes n ON n.id=p.id
         WHERE w.target_pk=?1 AND {visible} ORDER BY p.id"
    ))?;
    let mut statement=db.prepare("SELECT e.source_id,e.target_id,e.source_file,e.source_location,e.world,g.unit_pk,g.target_id,e.metadata,e.begin_line,e.begin_column,e.end_line,e.end_column,e.source_ordinal,e.fact_hash,e.fact_ordinal FROM edges e JOIN graph_edges g ON g.id=e.id WHERE e.relation='INJECTS' AND e.language='java' AND e.is_external=0 AND e.source_id IS NOT NULL AND e.target_id IS NOT NULL ORDER BY e.id")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        check()?;
        let source: String = row.get(0)?;
        let target: String = row.get(1)?;
        let unit: i64 = row.get(5)?;
        let target_pk: i64 = row.get(6)?;
        let mut candidates = Vec::<String>::new();
        let mut matching = implementations.query(params![target_pk, unit])?;
        while let Some(implementation) = matching.next()? {
            check()?;
            candidates.push(implementation.get(0)?);
        }
        if candidates.is_empty() {
            continue;
        }
        let confidence = if candidates.len() == 1 {
            "INFERRED"
        } else {
            "AMBIGUOUS"
        };
        let file: Option<String> = row.get(2)?;
        let location: Option<String> = row.get(3)?;
        let world: String = row.get(4)?;
        let raw: Option<String> = row.get(7)?;
        let range = [
            row.get::<_, Option<i64>>(8)?,
            row.get(9)?,
            row.get(10)?,
            row.get(11)?,
            row.get(12)?,
        ];
        let incoming: Option<Vec<u8>> = row.get(13)?;
        let ordinal: i64 = row.get(14)?;
        let mut details = match raw {
            Some(raw) => serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&raw)?,
            None => serde_json::Map::new(),
        };
        details.insert("via".into(), "injection".into());
        details.insert("source".into(), target.clone().into());
        details.insert("candidates".into(), serde_json::json!(candidates));
        let metadata = serde_json::to_string(&details)?;
        // The public identity must survive a full rebuild. Physical row and unit keys cannot
        // distinguish occurrences, nor can a line number identify a parameter.
        let mut hash = sha2::Sha256::new();
        hash.update(serde_json::to_vec(&(
            "derived-wiring",
            &world,
            &source,
            &file,
            &location,
            range,
            incoming,
            &metadata,
        ))?);
        for candidate in &candidates {
            check()?;
            let digest = hash.clone().chain_update(candidate.as_bytes()).finalize();
            let identity = &digest[..16];
            let retained: Option<i64> = db
                .query_row(
                    "SELECT id FROM graph_edges WHERE relation='WIRES' AND host_derived=1
                 AND fact_hash=? AND fact_ordinal=? AND unit_pk=?",
                    params![identity, ordinal, unit],
                    |r| r.get(0),
                )
                .optional()?;
            let id = if let Some(id) = retained {
                id
            } else {
                db.execute(
                    "INSERT INTO graph_edges(source_id,target_id,relation,confidence,source_file,source_location,metadata,producer_id,world,unit_pk,host_derived,
                    language,begin_line,begin_column,end_line,end_column,source_ordinal,fact_hash,fact_ordinal)
                    VALUES((SELECT node_pk FROM graph_nodes WHERE id=?),(SELECT node_pk FROM graph_nodes WHERE id=?),
                            'WIRES',?,(SELECT file_pk FROM source_files WHERE path=?),?,?,'derived-wiring',(SELECT world_pk FROM worlds WHERE value=?),?,1,
                            'java',?,?,?,?,?,?,?)",
                    params![source,candidate,confidence,file,location,metadata,world,unit,range[0],range[1],range[2],range[3],range[4],identity,ordinal],
                )?;
                db.last_insert_rowid()
            };
            db.execute("INSERT INTO wanted_wires VALUES(?)", [id])?;
        }
    }
    drop(rows);
    drop(statement);
    drop(implementations);
    db.execute_batch(
        "DELETE FROM graph_edges WHERE host_derived=1 AND id NOT IN(SELECT id FROM wanted_wires);
         DROP TABLE wiring_implementations;
         DROP TABLE wanted_wires;",
    )?;
    Ok(())
}
