use anyhow::Result;
use codeana_contracts::{
    fixture_graph,
    graph::{Row, cell},
};
use codeana_model::{
    AnalysisHeader, AnalysisResult, DomainError, ErrorCode, Manifest, Operation, OperationArgs,
    Revision, SourceUnit, TaskInput, hash,
};
use codeana_storage::Store;
use std::collections::BTreeMap;
fn revision() -> Revision {
    Revision {
        archive: Default::default(),
        unit_ownership: None,
        id: String::new(),
        target: "t".into(),
        project: "p".into(),
        checkout: "c".into(),
        manifest: Manifest::default(),
        profile: "profile".into(),
        producer: "mock".into(),
        created: 0,
    }
}
fn result() -> AnalysisResult {
    AnalysisResult {
        mode: codeana_model::AnalysisMode::Full,
        baseline: String::new(),
        manifest: Manifest::default().id(),
        profile: "profile".into(),
        producer: "mock".into(),
        replacements: vec![],
        facts: vec![],
    }
}
fn captured(store: &Store) -> (Revision, AnalysisHeader, Vec<Row>) {
    let bytes = b"class A {}".to_vec();
    let digest = hash(&bytes);
    store
        .put_blobs(&BTreeMap::from([(digest.clone(), bytes)]))
        .unwrap();
    let mut revision = revision();
    revision.manifest.files.push(SourceUnit {
        path: "A.java".into(),
        hash: digest,
        size: 10,
        module: "app".into(),
        world: "main".into(),
        scope: "MAIN".into(),
        language: "java".into(),
        auxiliary: false,
    });
    let mut result = result();
    result.manifest = revision.manifest.id();
    result.facts.push(serde_json::from_value(serde_json::json!({"id":"a","signature":"A","kind":"declaration","source":"A.java","owner":{"world":"main","producer":"mock","kind":"source","id":"A.java"},"origin":"mock"})).unwrap());
    let rows = fixture_graph::rows(&revision.manifest, &result.facts);
    (revision, result.header(), rows)
}
#[test]
fn regression_package_visibility() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path())?;
    use codeana_contracts::graph_rows::{DeclarationRow, GraphRow};
    let (mut revision, mut header, template) = captured(&store);
    let mut other = revision.manifest.files[0].clone();
    other.world = "other".into();
    revision.manifest.files.push(other);
    header.manifest = revision.manifest.id();
    let mut rows = Vec::new();
    for (world, visibility) in [("main", "package"), ("other", "private")] {
        let mut node = template[0].clone();
        node.world = world.into();
        node.cells[0].value = Some(cell::Value::Text(format!("type-{world}")));
        node.cells[1].value = Some(cell::Value::Text("fixture.Type".into()));
        rows.push(node);
        rows.push(
            DeclarationRow {
                symbol_id: Some("fixture.Type".into()),
                domain: Some("language".into()),
                language: Some("java".into()),
                provider_id: Some("java-core".into()),
                entity_kind: Some("type".into()),
                language_kind: Some("CLASS".into()),
                qualified_name: Some("fixture.Type".into()),
                label: Some("Type".into()),
                kind: Some("CLASS".into()),
                declaration_kind: Some("type".into()),
                type_kind: Some("class".into()),
                visibility: Some(visibility.into()),
                modifiers: Some("[]".into()),
                declared_modifiers: Some("[]".into()),
                implicit_modifiers: Some("[]".into()),
                source_file: Some("A.java".into()),
                module: Some("app".into()),
                scope: Some("MAIN".into()),
                nesting_depth: Some(0),
                direct_member: Some(1),
                synthetic: Some(0),
                binding_resolved: Some(1),
                producer_id: Some("java-core".into()),
                ..Default::default()
            }
            .into_row(world),
        );
    }
    let candidate = store.stage_graph_records(
        revision.clone(),
        &header,
        rows.into_iter().map(Ok),
        "",
        || Ok(()),
    )?;
    let first = store.publish_staged(candidate, "declaration-worlds")?;
    let reader = store.read(&first.id)?;

    let search = |visibility: &str| {
        let query = OperationArgs {
            operation: Operation::SearchCode,
            visibility: visibility.into(),
            ..Default::default()
        };
        codeana_query::run(&reader, &query, &|_| unreachable!())
    };
    let package = search("package")?;
    let alias = search("package-private")?;
    let private = search("private")?;
    assert_eq!(package.records.len(), 1);
    assert_eq!(private.records.len(), 1);
    assert_ne!(
        serde_json::to_value(&package.records)?,
        serde_json::to_value(&private.records)?
    );
    assert_eq!(
        serde_json::to_value(&alias.records)?,
        serde_json::to_value(&package.records)?
    );
    assert_eq!(alias.evidence, package.evidence);
    for value in ["crate", "restricted", "module", "namespace", "local"] {
        let empty = search(value)?;
        assert!(empty.records.is_empty());
        assert_eq!(empty.evidence, package.evidence);
        let invalid = TaskInput {
            command: codeana_model::OperationArgs {
                operation: Operation::Calls,
                selector: "fixture.Type".into(),
                visibility: value.into(),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(
            codeana_application::preflight_request(&invalid)
                .unwrap_err()
                .downcast_ref::<DomainError>()
                .unwrap()
                .code,
            ErrorCode::InvalidArgument
        );
    }
    assert_eq!(
        search("invalid")
            .unwrap_err()
            .downcast_ref::<DomainError>()
            .unwrap()
            .code,
        ErrorCode::InvalidVisibility
    );
    Ok(())
}
