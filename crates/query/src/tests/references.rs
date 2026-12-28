use super::*;

#[test]
fn outgoing_references_filter_relations_and_preserve_occurrences() {
    let mut reader = navigation_fixture();
    let mut reference = reader.facts[3].clone();
    reference.kind = FactKind::Reference;
    reference.source_id = "caller".into();
    reference.target = "callee".into();
    for (id, relation) in [
        ("read-one", "reads"),
        ("read-two", "reads"),
        ("write", "writes"),
    ] {
        reference.id = id.into();
        reference.relation = relation.into();
        reader.facts.push(reference.clone());
    }
    let request = OperationArgs {
        operation: codeana_model::Operation::References,
        selector: "caller".into(),
        direction: codeana_model::Direction::Outgoing,
        relation: "reads".into(),
        ..Default::default()
    };
    let result = run(&reader, &request, &|_| bail!("no source")).unwrap();
    assert_eq!(result.records.len(), 2);
    assert!(
        result
            .records
            .iter()
            .all(|row| row.wire().unwrap()["relation"] == "reads")
    );
    let incoming = run(
        &reader,
        &OperationArgs {
            selector: "callee".into(),
            module: "b".into(),
            direction: codeana_model::Direction::Incoming,
            ..request
        },
        &|_| bail!("no source"),
    )
    .unwrap();
    assert_eq!(incoming.records.len(), 2);
    assert!(
        incoming
            .records
            .iter()
            .all(|row| row.wire().unwrap()["source"] == "a/Api.java")
    );
}
#[test]
fn overview_relation_groups_follow_the_copied_graph_mapping() {
    let selected = overview_relations(" type, config, reads, CALLS,INHERITS,type ").unwrap();
    assert!(selected.contains(&"reflection_lookup".into()));
    assert!(selected.contains(&"type_reference".into()));
    assert!(selected.contains(&"config_member".into()));
    assert!(selected.contains(&"unresolved_config".into()));
    assert!(selected.contains(&"wires_possible".into()));
    assert!(selected.contains(&"calls".into()));
    assert!(selected.contains(&"extends".into()));
    assert_eq!(
        selected.iter().filter(|r| *r == "type_reference").count(),
        1
    );
    assert!(!selected.contains(&"contains".into()));
    let all = overview_relations("all").unwrap();
    assert!(all.contains(&"writes".into()));
    assert_eq!(reference_relations("").unwrap(), all);
    for name in [
        "references",
        "reads_writes",
        "xml_refers_to",
        "handles",
        "uses_type",
    ] {
        assert!(all.iter().any(|s| s == name));
    }
    assert_eq!(
        reference_relations("reads,writes")
            .unwrap()
            .iter()
            .filter(|v| v.as_str() == "reads_writes")
            .count(),
        1
    );
    assert!(!all.contains(&"calls".into()));
    assert!(!all.contains(&"extends".into()));
    assert!(overview_relations("calls,").is_err());
    assert!(overview_relations("").unwrap().is_empty());
}
#[test]
fn overview_rejects_unknown_relation_before_reading() {
    let request = OperationArgs {
        operation: codeana_model::Operation::Overview,
        overview_section: "dependencies".into(),
        relation: "unknown-group".into(),
        ..Default::default()
    };
    assert!(preflight(&request).is_err());
}

#[test]
fn explicit_edge_names_and_aliases_use_the_same_filter() {
    assert_eq!(
        overview_relations("IMPLEMENTS").unwrap(),
        vec!["implements"]
    );
    for (alias, canonical) in [
        ("INJECTS", "injects_possible"),
        ("WIRES", "wires_possible"),
        ("handles_possible", "handles"),
        ("BINDS_TO", "binds_to,config_member"),
    ] {
        assert_eq!(
            reference_relations(alias).unwrap(),
            reference_relations(canonical).unwrap()
        );
    }
    assert!(reference_relations("IMPLEMENTS").is_err());
    assert!(reference_relations("reads,unknown").is_err());
}
