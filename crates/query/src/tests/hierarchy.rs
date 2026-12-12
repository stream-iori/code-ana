use super::*;

#[test]
fn runtime_candidates_traverse_abstract_types_preserve_proofs_and_exclude_seed() {
    let reader = hierarchy_fixture();
    let request = OperationArgs {
        operation: codeana_model::Operation::RuntimeImplementations,
        selector: "api".into(),
        module: "a".into(),
        depth: 4,
        ..Default::default()
    };
    let result = run(&reader, &request, &|_| bail!("no source")).unwrap();
    assert_eq!(
        result
            .records
            .iter()
            .map(|r| r.wire().unwrap()["id"].as_str().unwrap().to_owned())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["concrete".to_owned(), "final".to_owned()])
    );
    let leaf = result
        .records
        .iter()
        .find(|r| r.wire().unwrap()["id"] == "final")
        .unwrap();
    assert_eq!(
        leaf.wire().unwrap()["runtime_implementation"]["proof"],
        json!(["e1", "e2", "e3"])
    );
    assert_eq!(
        leaf.wire().unwrap()["runtime_implementation"]["reason"],
        "java.final_class"
    );
    assert!(result.evidence.enumeration);
    assert!(!result.evidence.semantic);
    let limited = run(
        &reader,
        &OperationArgs {
            depth: 1,
            ..request.clone()
        },
        &|_| bail!("no source"),
    )
    .unwrap();
    assert!(limited.records.is_empty());
    assert!(!limited.evidence.enumeration);
    assert!(limited.evidence.limits.contains(&"depth".into()));
    let pipeline = run(
        &reader,
        &OperationArgs {
            operation: codeana_model::Operation::Pipeline,
            stages: vec![
                Stage {
                    operation: codeana_model::Operation::RuntimeImplementations,
                    selector: "api".into(),
                    depth: 4,
                    ..Default::default()
                },
                Stage {
                    operation: codeana_model::Operation::Resolve,
                    ..Default::default()
                },
            ],
            ..Default::default()
        },
        &|_| bail!("no source"),
    )
    .unwrap();
    assert_eq!(pipeline.records.len(), 2);
}
#[test]
fn runtime_instantiability_filters_and_incoming_coverage_are_explicit() {
    let mut reader = hierarchy_fixture();
    let request = OperationArgs {
        operation: codeana_model::Operation::RuntimeImplementations,
        selector: "api".into(),
        depth: 4,
        instantiability: codeana_model::Instantiability::Unknown,
        module: "a".into(),
        ..Default::default()
    };
    let result = run(&reader, &request, &|_| bail!("no source")).unwrap();
    assert_eq!(result.records.len(), 1);
    assert_eq!(result.records[0].wire().unwrap()["id"], "unknown");
    let all = run(
        &reader,
        &OperationArgs {
            instantiability: codeana_model::Instantiability::All,
            ..request.clone()
        },
        &|_| bail!("no source"),
    )
    .unwrap();
    assert_eq!(all.records.len(), 4);
    assert!(
        all.records
            .iter()
            .any(|row| row.wire().unwrap()["id"] == "abstract"
                && row.wire().unwrap()["runtime_implementation"]["instantiability"] == "no")
    );
    let mut incomplete = reader.facts[1].clone();
    incomplete.id = "coverage-b".into();
    incomplete.kind = FactKind::Coverage;
    incomplete.status = "partial".into();
    incomplete.evidence_complete = false;
    reader.facts.push(incomplete);
    let result = run(&reader, &request, &|_| bail!("no source")).unwrap();
    assert!(
        result
            .evidence
            .reasons
            .iter()
            .any(|reason| reason.starts_with("coverage:b/"))
    );
    assert!("no".parse::<Instantiability>().is_err());
    assert!(
        preflight(&OperationArgs {
            operation: codeana_model::Operation::Resolve,
            ..request
        })
        .is_err()
    );
}
#[test]
fn transitive_hierarchy_preserves_direct_default_cycles_and_depth_limits() {
    let reader = hierarchy_fixture();
    let request = OperationArgs {
        operation: codeana_model::Operation::TypeRelations,
        selector: "api".into(),
        direction: codeana_model::Direction::Incoming,
        module: "a".into(),
        depth: 4,
        ..Default::default()
    };
    let direct = run(&reader, &request, &|_| bail!("no source")).unwrap();
    assert_eq!(direct.records.len(), 2);
    assert!(
        direct
            .records
            .iter()
            .all(|row| row.wire().unwrap().get("depth").is_none())
    );
    let all = run(
        &reader,
        &OperationArgs {
            transitive: true,
            ..request.clone()
        },
        &|_| bail!("no source"),
    )
    .unwrap();
    assert_eq!(all.records.len(), 5);
    assert!(all.evidence.enumeration);
    let back_edge = run(
        &reader,
        &OperationArgs {
            transitive: true,
            depth: 3,
            ..request.clone()
        },
        &|_| bail!("no source"),
    )
    .unwrap();
    assert!(back_edge.evidence.limits.contains(&"depth".into()));
    let limited = run(
        &reader,
        &OperationArgs {
            transitive: true,
            depth: 1,
            ..request
        },
        &|_| bail!("no source"),
    )
    .unwrap();
    assert_eq!(limited.records.len(), 2);
    assert!(limited.evidence.limits.contains(&"depth".into()));
    assert!(
        preflight(&OperationArgs {
            operation: codeana_model::Operation::Calls,
            transitive: true,
            ..Default::default()
        })
        .is_err()
    );
    let mut callable = hierarchy_fixture();
    for fact in &mut callable.facts {
        if fact.kind == FactKind::Relation {
            fact.relation = "overrides".into();
        }
    }
    let result = run(
        &callable,
        &OperationArgs {
            operation: codeana_model::Operation::CallableRelations,
            selector: "final".into(),
            transitive: true,
            depth: 2,
            ..Default::default()
        },
        &|_| bail!("no source"),
    )
    .unwrap();
    assert_eq!(result.records.len(), 2);
    assert!(result.evidence.limits.contains(&"depth".into()));
}
