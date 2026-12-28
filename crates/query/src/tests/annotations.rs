use super::*;

#[test]
fn meta_annotation_depth_and_duplicate_producer_pairs_are_explicit() {
    let mut reader = navigation_fixture();
    let mut direct = reader.facts[0].clone();
    direct.id = "annotation".into();
    direct.kind = FactKind::Facet;
    direct.subject = "caller".into();
    direct.relation = "java.annotation".into();
    direct
        .attributes
        .set_wire_field("annotation".into(), json!("A0"));
    reader.facts.push(direct);
    for index in 0..18 {
        let mut meta = reader.facts[0].clone();
        meta.id = format!("meta{index}").into();
        meta.kind = FactKind::Facet;
        meta.relation = "java.annotation.meta".into();
        meta.attributes
            .set_wire_field("annotation".into(), json!(format!("A{index}")));
        meta.attributes
            .set_wire_field("meta_annotation".into(), json!(format!("A{}", index + 1)));
        meta.attributes
            .set_wire_field("raw_name".into(), json!("z"));
        reader.facts.push(meta);
    }
    let mut duplicate = reader.facts[reader.facts.len() - 18].clone();
    duplicate.id = "duplicate-producer".into();
    duplicate
        .attributes
        .set_wire_field("raw_name".into(), json!("a"));
    reader.facts.push(duplicate);
    let request: OperationArgs =
        serde_json::from_value(json!({"operation":"annotations","selector":"caller","meta":true}))
            .unwrap();
    let output = run(&reader, &request, &|_| bail!("no source")).unwrap();
    assert_eq!(output.records.len(), 17);
    assert!(!output.evidence.enumeration);
    assert!(output.evidence.limits.contains(&"depth".into()));
    assert_eq!(
        output
            .records
            .iter()
            .find(|row| row.wire().unwrap()["attributes"]["annotation"] == "A1")
            .unwrap()
            .wire()
            .unwrap()["attributes"]["raw_name"],
        "a"
    );
}
#[test]
fn meta_annotation_uncertain_path_never_recovers_exactness_at_a_later_edge() {
    let mut reader = navigation_fixture();
    for (id, parent, relation, annotation, target, resolution) in [
        ("direct", "caller", "java.annotation", "A", "", "exact"),
        ("ab", "", "java.annotation.meta", "A", "B", "heuristic"),
        ("bc", "", "java.annotation.meta", "B", "C", "exact"),
    ] {
        let mut fact = reader.facts[0].clone();
        fact.id = id.into();
        fact.subject = parent.into();
        fact.kind = FactKind::Facet;
        fact.relation = relation.into();
        fact.attributes.annotation = annotation.to_owned().into();
        fact.attributes.meta_annotation = target.to_owned().into();
        fact.attributes.resolution = resolution.to_owned().into();
        reader.facts.push(fact);
    }
    let output = run(
        &reader,
        &OperationArgs {
            operation: Operation::Annotations,
            selector: "caller".into(),
            meta: true,
            ..Default::default()
        },
        &|_| bail!("no source"),
    )
    .unwrap();
    let leaf = output
        .records
        .iter()
        .map(|r| r.wire().unwrap())
        .find(|r| r["attributes"]["annotation"] == "C")
        .unwrap();
    assert_eq!(leaf["evidence_complete"], false);
    assert_eq!(leaf["status"], "possible");
    assert!(!output.evidence.semantic);
}

#[test]
fn meta_annotations_preserve_paths_occurrences_and_stop_cycles() {
    let mut reader = navigation_fixture();
    for (id, parent, relation, annotation, meta) in [
        ("direct1", "caller", "java.annotation", "A", ""),
        ("direct2", "caller", "java.annotation", "A", ""),
        ("ab", "", "java.annotation.meta", "A", "B"),
        ("ac", "", "java.annotation.meta", "A", "C"),
        ("bd", "", "java.annotation.meta", "B", "D"),
        ("cd", "", "java.annotation.meta", "C", "D"),
        ("da", "", "java.annotation.meta", "D", "A"),
    ] {
        let mut fact = reader.facts[0].clone();
        fact.id = id.into();
        fact.kind = FactKind::Facet;
        fact.subject = parent.into();
        fact.relation = relation.into();
        fact.attributes
            .set_wire_field("annotation".into(), json!(annotation));
        fact.attributes
            .set_wire_field("meta_annotation".into(), json!(meta));
        reader.facts.push(fact);
    }
    let req: OperationArgs =
        serde_json::from_value(json!({"operation":"annotations","selector":"caller","meta":true}))
            .unwrap();
    let out = run(&reader, &req, &|_| bail!("no source")).unwrap();
    let mut paths = out
        .records
        .iter()
        .map(|r| {
            r.wire().unwrap()["attributes"]["via"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect::<Vec<_>>();
    paths.sort();
    assert_eq!(
        paths,
        [
            "A", "A", "A>B", "A>B", "A>B>D", "A>B>D", "A>C", "A>C", "A>C>D", "A>C>D"
        ]
    );
    assert!(out.evidence.enumeration);
    let plain = run(
        &reader,
        &OperationArgs {
            operation: codeana_model::Operation::Annotations,
            selector: "caller".into(),
            ..Default::default()
        },
        &|_| bail!("no source"),
    )
    .unwrap();
    assert_eq!(plain.records.len(), 2);
    let invalid: OperationArgs =
        serde_json::from_value(json!({"operation":"resolve","selector":"caller","meta":true}))
            .unwrap();
    assert!(preflight(&invalid).is_err());
}
