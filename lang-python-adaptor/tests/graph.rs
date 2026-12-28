use codeana_model::{
    AnalysisHeader, AnalysisMode, Manifest, Operation, OperationArgs, Revision, SourceUnit, hash,
    python,
};
use codeana_python_adaptor::{FrozenModule, analyze, frozen::WorldAnalysis, records};
use codeana_storage::Store;
use std::collections::BTreeMap;

fn frozen_source(source: &str) -> (FrozenModule, python::Context, Manifest) {
    let module = FrozenModule {
        name: "main".into(),
        path: "main.py".into(),
        source: source.into(),
    };
    let context = python::Context {
        publish_roots: None,
        gaps: vec![],
        id: "main".into(),
        module: "app".into(),
        scope: "MAIN".into(),
        python_version: "3.12".into(),
        platform: "darwin".into(),
        roots: vec!["app".into()],
    };
    let manifest = Manifest {
        files: vec![SourceUnit {
            path: module.path.clone(),
            hash: hash(source),
            size: source.len() as u64,
            module: context.module.clone(),
            world: context.world(&[]),
            scope: context.scope.clone(),
            language: "python".into(),
            auxiliary: false,
        }],
    };
    (module, context, manifest)
}

#[test]
fn python_docstrings_keep_the_original_range_and_their_declaration_link() -> anyhow::Result<()> {
    use codeana_contracts::graph::{Cell, Table, cell};

    let source = "def entry():\r\n    \"\"\"Maintain 😀\"\"\"\r    return 1\n";
    let (module, context, manifest) = frozen_source(source);
    let analysis = analyze(std::slice::from_ref(&module), "3.12", "darwin")?;
    let mut rows = vec![];
    records::emit(
        &[WorldAnalysis {
            world: context.world(&[]),
            owners: Default::default(),
            context,
            modules: vec![module],
            analysis,
        }],
        &manifest,
        "profile",
        |row| {
            rows.push(row);
            Ok(())
        },
    )?;
    let comment = rows
        .iter()
        .find(|row| row.table == Table::Comment as i32)
        .unwrap();
    let begin = source.find("\"\"\"").unwrap();
    let end = source.find("\r    return").unwrap();
    let columns = source[begin..end].encode_utf16().count() as i64;
    assert_eq!(
        comment.cells[9..15],
        [begin as i64, end as i64, 2, 5, 2, 5 + columns].map(|value| Cell {
            value: Some(cell::Value::Integer(value))
        }),
    );
    assert!(rows.iter().any(|row| {
        row.table == Table::CommentLink as i32
            && row.cells[0] == comment.cells[0]
            && row.cells[1].value == Some(cell::Value::Text("documents".into()))
            && row.cells[2].value.is_some()
    }));
    Ok(())
}

#[test]
fn inferred_graph_survives_storage_and_unknowns_keep_python_identity() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let store = Store::open(home.path())?;
    let source = include_str!("../../fixtures/python/inference/main.py");
    let (module, context, manifest) = frozen_source(source);
    store.put_blobs(&BTreeMap::from([(
        hash(source),
        source.as_bytes().to_vec(),
    )]))?;
    let mut analysis = analyze(std::slice::from_ref(&module), "3.12", "darwin")?;
    // Pyrefly can return a source definition that the adapter does not extract.
    // Such a reference must publish as a coverage gap, not an invalid edge.
    analysis.references.push(codeana_python_adaptor::Reference {
        relation: "REFERENCES".into(),
        path: module.path.clone(),
        start: 0,
        end: 1,
        targets: vec![codeana_python_adaptor::Target {
            name: "main.unextracted".into(),
            path: module.path.clone(),
            start: source.len() as u32,
            end: source.len() as u32,
            module: "main".into(),
            kind: codeana_model::ExternalTargetKind::Unknown,
        }],
    });
    let mut rows = vec![];
    records::emit(
        &[WorldAnalysis {
            owners: Default::default(),
            world: context.world(&[]),
            context,
            modules: vec![module],
            analysis,
        }],
        &manifest,
        "profile",
        |row| {
            rows.push(Ok(row));
            Ok(())
        },
    )?;
    let revision = Revision {
        archive: Default::default(),
        unit_ownership: None,
        id: String::new(),
        target: "target".into(),
        project: "project".into(),
        checkout: "checkout".into(),
        manifest: manifest.clone(),
        profile: "profile".into(),
        producer: python::PRODUCER.into(),
        created: 0,
    };
    let header = AnalysisHeader {
        mode: AnalysisMode::Full,
        baseline: String::new(),
        manifest: manifest.id(),
        profile: revision.profile.clone(),
        producer: revision.producer.clone(),
        replacements: vec![],
    };
    let candidate =
        store.stage_graph_records(revision, &header, rows.into_iter(), "", || Ok(()))?;
    let revision = store.publish_staged(candidate, "fixture")?;
    assert!(
        !store
            .worktree_evidence(&revision.target, &revision.id)?
            .semantic
    );
    let db = rusqlite::Connection::open(
        home.path()
            .join("projects")
            .join(codeana_model::hash(&revision.target))
            .join("facts.db"),
    )?;
    let count = |sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0));
    assert!(count("SELECT count(*) FROM nodes WHERE language='python'")? > 10);
    assert!(count("SELECT count(*) FROM call_sites WHERE language='python'")? > 5);
    assert_eq!(
        count("SELECT count(*) FROM call_sites WHERE language='java'")?,
        0
    );
    assert!(count("SELECT count(*) FROM edges WHERE relation='CONTAINS'")? > 5);
    assert!(
        count(
            "SELECT count(*) FROM analysis_coverage WHERE codes LIKE '%reference_target_not_extracted%'"
        )? > 0
    );
    assert!(
        count(
            "SELECT count(*) FROM call_site_targets WHERE target_id IN (SELECT id FROM nodes WHERE qualified_name='main.Service.run')"
        )? >= 2
    );
    assert!(count("SELECT count(*) FROM call_sites WHERE resolution_status='unresolved'")? > 0);
    let samples: String = db.query_row(
        "SELECT value FROM project_meta WHERE key LIKE 'python.extraction_samples.%'",
        [],
        |r| r.get(0),
    )?;
    let samples: serde_json::Value = serde_json::from_str(&samples)?;
    assert!(
        samples["dynamic_any"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["backend_target_count"] == 0)
    );
    assert!(
        samples["reference_target_not_extracted"]
            .as_array()
            .is_some()
    );
    assert!(
        samples
            .as_object()
            .unwrap()
            .values()
            .all(|v| v.as_array().unwrap().len() <= 3)
    );
    let logical = |connection: &rusqlite::Connection,
                   sql: &str|
     -> rusqlite::Result<Vec<Vec<rusqlite::types::Value>>> {
        let mut statement = connection.prepare(sql)?;
        let width = statement.column_count();
        statement
            .query_map([], |row| (0..width).map(|i| row.get(i)).collect())?
            .collect()
    };
    let queries = [
        "SELECT count(*) FROM nodes",
        "SELECT count(*) FROM edges",
        "SELECT count(*) FROM call_sites",
        "SELECT count(*) FROM analysis_coverage",
        "SELECT id,hex(fact_hash) FROM nodes ORDER BY id",
        "SELECT hex(fact_hash),fact_ordinal FROM edges ORDER BY 1,2",
        "SELECT hex(c.stable_hash),o.caller_id,o.source_file,c.resolution_status,t.target_id,t.external_target_fqn FROM call_sites c JOIN call_site_owners o USING(owner_pk) LEFT JOIN call_site_targets t ON t.call_site_pk=c.site_pk ORDER BY 1,5,6",
        "SELECT * FROM analysis_coverage ORDER BY source_file,world",
    ];
    let expected = queries
        .iter()
        .map(|sql| logical(&db, sql))
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let graph_path = db.path().expect("worktree graph").to_owned();
    drop(db);
    let baseline = revision.id.clone();
    let reuse = AnalysisHeader {
        mode: AnalysisMode::Delta,
        baseline: baseline.clone(),
        manifest: revision.manifest.id(),
        profile: revision.profile.clone(),
        producer: revision.producer.clone(),
        replacements: vec![],
    };
    let candidate = store.stage_graph_records(
        revision.clone(),
        &reuse,
        std::iter::empty(),
        &baseline,
        || Ok(()),
    )?;
    let reused = store.publish_staged(candidate, "unchanged")?;
    let reused_db = rusqlite::Connection::open(graph_path)?;
    for (sql, before) in queries.into_iter().zip(expected) {
        assert_eq!(before, logical(&reused_db, sql)?, "{sql}");
    }
    let reader = store.read(&reused.id)?;
    for (operation, selector) in [
        (Operation::Resolve, "factory"),
        (Operation::Structure, "Service"),
        (Operation::Calls, "exercise"),
        (Operation::References, "factory"),
    ] {
        let result = codeana_query::run(
            &reader,
            &OperationArgs {
                operation,
                selector: selector.into(),
                ..Default::default()
            },
            &|unit| store.blob(&unit.hash),
        )?;
        assert!(!result.records.is_empty(), "{operation}: {selector}");
    }
    Ok(())
}

#[test]
fn decorators_defaults_and_nested_lambdas_keep_their_own_calls() -> anyhow::Result<()> {
    use codeana_contracts::graph_rows::{EdgeView, NodeView};

    let source = "def leaf(x: int) -> int: return x
def wrap(n): return lambda fn: fn
@wrap(leaf(1))
def outer(n: int = leaf(2)):
    later = lambda: leaf(3)
    return leaf(4)
";
    let (module, context, manifest) = frozen_source(source);
    let analysis = analyze(std::slice::from_ref(&module), "3.12", "darwin")?;
    let mut rows = vec![];
    records::emit(
        &[WorldAnalysis {
            world: context.world(&[]),
            owners: Default::default(),
            context,
            modules: vec![module],
            analysis,
        }],
        &manifest,
        "profile",
        |row| {
            rows.push(row);
            Ok(())
        },
    )?;
    let names = rows
        .iter()
        .filter_map(NodeView::read)
        .map(|d| (d.id.unwrap(), d.label.unwrap()))
        .collect::<BTreeMap<_, _>>();
    let calls = rows
        .iter()
        .filter_map(EdgeView::read)
        .filter(|e| {
            e.relation == Some("CALLS")
                && e.resolved_target.and_then(|id| names.get(id).copied()) == Some("leaf")
        })
        .map(|e| (e.begin_line.unwrap(), names[e.resolved_source.unwrap()]))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(calls.len(), 4, "{calls:?}");
    assert!(calls[&3].starts_with("<decorator@"));
    assert!(calls[&4].starts_with("<default@"));
    assert!(calls[&5].starts_with("<lambda@"));
    assert_eq!(calls[&6], "outer");
    Ok(())
}
