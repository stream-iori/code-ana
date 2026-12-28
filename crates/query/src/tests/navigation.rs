use super::*;

#[test]
fn streamed_search_rejects_invalid_batches_before_delivery() {
    struct Batches {
        inner: MemoryReader,
        pages: Vec<Vec<Fact>>,
    }
    impl SourceContext for Batches {
        fn manifest(&self) -> &Manifest {
            self.inner.manifest()
        }
        fn revision(&self) -> &Revision {
            self.inner.revision()
        }
    }
    impl GraphAccess for Batches {
        fn select(&self, filter: &FactFilter) -> Result<Vec<Fact>, DomainError> {
            self.inner.select(filter)
        }
        fn scan(
            &self,
            filter: &FactFilter,
            after: &str,
            limit: usize,
        ) -> Result<Vec<Fact>, DomainError> {
            self.inner.scan(filter, after, limit)
        }
        fn scan_symbols(
            &self,
            _: &str,
            _: &FactFilter,
            _: &str,
            _: usize,
        ) -> Result<Vec<Fact>, DomainError> {
            panic!("streaming must use the visitor")
        }
        fn visit_symbols(
            &self,
            _: &str,
            _: &FactFilter,
            emit: &mut dyn FnMut(Vec<Fact>) -> bool,
        ) -> Result<(), DomainError> {
            for page in &self.pages {
                if !emit(page.clone()) {
                    return Ok(());
                }
            }
            Ok(())
        }
    }
    impl AnnotationReader for Batches {}
    impl OverviewReader for Batches {}
    impl DependencyReader for Batches {}

    let inner = navigation_fixture();
    let fact = inner.facts[0].clone();
    let mut reader = Batches {
        inner,
        pages: vec![vec![fact.clone(); 513]],
    };
    let req = Selection {
        selector: "caller".into(),
        ..Default::default()
    };
    let err = stream_search_query(&reader, &req, &mut |_| panic!("oversized batch")).unwrap_err();
    assert_eq!(
        err.downcast_ref::<DomainError>().unwrap().code,
        ErrorCode::InvalidScanBatchResult
    );

    let ids = CompiledQuery::compile(OperationArgs {
        operation: Operation::SearchCode,
        selector: "caller".into(),
        ..Default::default()
    })
    .unwrap();
    let invalid = |reader: &Batches| {
        ids.stream_identities(reader, &mut |_| Ok(()))
            .unwrap_err()
            .downcast::<DomainError>()
            .unwrap()
            .code
    };
    assert_eq!(invalid(&reader), ErrorCode::InvalidScanBatchResult);

    reader.pages = vec![vec![], vec![fact.clone()], vec![fact]];
    let mut sizes = Vec::new();
    let err = stream_search_query(&reader, &req, &mut |rows| {
        sizes.push(rows.len());
        Ok(())
    })
    .unwrap_err();
    assert_eq!(
        err.downcast_ref::<DomainError>().unwrap().code,
        ErrorCode::UnorderedScanResult
    );
    assert_eq!(sizes, [1]);
    assert_eq!(invalid(&reader), ErrorCode::UnorderedScanResult);

    let err = stream_search_query(&reader, &req, &mut |_| bail!("sink closed")).unwrap_err();
    assert_eq!(err.to_string(), "sink closed");
}

#[test]
fn symbol_search_does_not_treat_the_first_ten_thousand_as_complete() {
    let mut reader = navigation_fixture();
    let template = reader
        .facts
        .iter()
        .find(|f| f.kind == FactKind::Declaration)
        .unwrap()
        .clone();
    reader.facts = (0..10001)
        .map(|number| {
            let mut fact = template.clone();
            fact.id = format!("symbol-{number:05}").into();
            fact.name = "same".into();
            fact
        })
        .collect();
    let output = run(
        &reader,
        &OperationArgs {
            operation: codeana_model::Operation::SearchCode,
            selector: "same".into(),
            ..Default::default()
        },
        &|_| Ok(vec![]),
    )
    .unwrap();
    assert_eq!(output.records.len(), 10001);
    assert!(output.evidence.enumeration);
}
#[test]
fn configuration_names_and_structure_exclude_helper_facets() {
    let mut reader = navigation_fixture();
    for (id, parent, relation) in [
        ("bean", "", "java.bean"),
        ("property", "bean", "java.spring.xml"),
        ("binding", "bean", "java.binding"),
        ("metadata", "bean", "java.sofa"),
    ] {
        let mut node = reader.facts[0].clone();
        node.id = id.into();
        node.name = id.into();
        node.signature = if id == "metadata" {
            String::new()
        } else {
            format!("config:{id}")
        };
        node.kind = FactKind::Facet;
        node.subject = parent.into();
        node.relation = relation.into();
        reader.facts.push(node);
    }
    for selector in ["bean", "config:bean"] {
        let output = run(
            &reader,
            &OperationArgs {
                operation: codeana_model::Operation::Structure,
                selector: selector.into(),
                depth: 4,
                ..Default::default()
            },
            &|_| bail!("no source"),
        )
        .unwrap();
        assert_eq!(
            output
                .records
                .iter()
                .map(|row| row.wire().unwrap()["id"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>(),
            ["bean", "property"]
        );
    }
    assert!(
        run(
            &reader,
            &OperationArgs {
                operation: codeana_model::Operation::Resolve,
                selector: "config:binding".into(),
                ..Default::default()
            },
            &|_| bail!("no source")
        )
        .is_err()
    );
}
#[test]
fn incoming_sites_preserve_callers_outside_anchor_module() {
    let reader = navigation_fixture();
    let output = run(
        &reader,
        &OperationArgs {
            operation: codeana_model::Operation::CallSites,
            selector: "callee".into(),
            module: "b".into(),
            direction: codeana_model::Direction::Incoming,
            ..Default::default()
        },
        &|_| bail!("no source"),
    )
    .unwrap();
    assert_eq!(
        output
            .records
            .iter()
            .map(|r| r.wire().unwrap()["id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>(),
        ["site1"]
    );
}
#[test]
fn resolve_unique_is_checked_inside_selected_module() {
    let units = ["d", "b", "a", "c"].map(|module| SourceUnit {
        path: format!("{module}/Api.java"),
        hash: hash("source"),
        size: 6,
        module: module.into(),
        scope: "MAIN".into(),
        world: format!("{module}-main"),
        language: "java".into(),
        auxiliary: false,
    });
    let facts = units.iter().map(|unit| serde_json::from_value(json!({
        "id":unit.module, "kind":"declaration", "name":"Api", "signature":"p.Api", "source":unit.path,
        "owner":{"world":unit.world,"producer":"mock","kind":"source","id":unit.path}
    })).unwrap()).collect();
    let reader = MemoryReader {
        revision: Revision {
            archive: Default::default(),
            unit_ownership: None,
            id: "r".into(),
            target: "t".into(),
            project: "p".into(),
            checkout: "c".into(),
            manifest: Manifest {
                files: units.to_vec(),
            },
            profile: "p".into(),
            producer: "mock".into(),
            created: 0,
        },
        facts,
    };
    let mut request = OperationArgs {
        operation: Operation::Resolve,
        selector: "Api".into(),
        unique: true,
        ..Default::default()
    };
    let ambiguous = resolve_scoped(
        &reader,
        &CompiledQuery::compile(request.clone()).unwrap().selection,
        true,
    )
    .unwrap_err();
    assert_eq!(
        ambiguous.downcast_ref::<DomainError>().unwrap().code,
        ErrorCode::AmbiguousSelector
    );
    assert!(
        ambiguous
            .to_string()
            .contains("Candidate IDs: a, b, c. Omit --unique")
    );

    request.module = "b".into();
    let result = run(&reader, &request, &|_| bail!("no source")).unwrap();
    assert_eq!(result.records.len(), 1);
    assert_eq!(result.records[0].wire().unwrap()["id"], "b");
}
#[test]
fn auxiliary_source_navigation_uses_captured_declaration_without_rebinding() {
    let text = "class Api { void read() { /* 汉 */ } }";
    let start = text.find("void read()").unwrap() as u64;
    let end = (text.rfind('}').unwrap() - 1) as u64;
    let source = SourceUnit {
        path: "lib/Api.java".into(),
        hash: hash(text),
        size: text.len() as u64,
        module: "lib".into(),
        world: "lib-main".into(),
        scope: "MAIN".into(),
        language: "java".into(),
        auxiliary: false,
    };
    let declaration: Fact = serde_json::from_value(json!({
        "id":"producer-method", "kind":"declaration", "source":source.path,
        "owner":{"world":source.world,"producer":"javac-v3","kind":"source","id":source.path},
        "signature":"Api#read()", "origin":"javac", "span":{"start":start,"end":end}
    }))
    .unwrap();
    let auxiliary: Fact = serde_json::from_value(json!({
        "id":"consumer-method", "kind":"external_symbol", "signature":"Api#read()", "origin":"javac",
        "owner":{"world":"app-main","producer":"javac-v3","kind":"context","id":"app@MAIN"},
        "attributes":{"source_available":false,"source_origin":{
            "path":source.path,"hash":source.hash,"world":source.world,"module":source.module,"scope":source.scope
        }}
    })).unwrap();
    let reader = MemoryReader {
        revision: Revision {
            archive: Default::default(),
            unit_ownership: None,
            id: "rev".into(),
            target: "t".into(),
            project: "p".into(),
            checkout: "c".into(),
            manifest: Manifest {
                files: vec![source.clone()],
            },
            profile: "profile".into(),
            producer: "javac".into(),
            created: 0,
        },
        facts: vec![declaration, auxiliary.clone()],
    };
    let request = OperationArgs {
        operation: codeana_model::Operation::Source,
        selector: auxiliary.id.to_string(),
        unique: true,
        ..Default::default()
    };
    let output = run(&reader, &request, &|captured| {
        assert_eq!(captured, &source);
        Ok(text.as_bytes().to_vec())
    })
    .unwrap();
    assert_eq!(output.records.len(), 1);
    assert_eq!(
        output.records[0].wire().unwrap()["text"],
        &text[start as usize..end as usize]
    );
    assert_eq!(output.records[0].wire().unwrap()["path"], source.path);
    assert_eq!(resolve(&reader, &auxiliary.id, true).unwrap()[0], auxiliary);
    assert!(
        run(&reader, &request, &|_| Ok(b"changed".to_vec()))
            .unwrap_err()
            .to_string()
            .contains("SOURCE_HASH_MISMATCH")
    );

    for change in [
        "stale-hash",
        "wrong-module",
        "wrong-scope",
        "wrong-world",
        "binary-only",
        "missing-producer",
        "modeled-only",
        "ambiguous",
    ] {
        let mut altered = MemoryReader {
            revision: reader.revision.clone(),
            facts: reader.facts.clone(),
        };
        match change {
            "stale-hash" => {
                altered.facts[1]
                    .attributes
                    .source_origin
                    .as_mut()
                    .unwrap()
                    .hash = "stale".into()
            }
            "wrong-module" => {
                altered.facts[1]
                    .attributes
                    .source_origin
                    .as_mut()
                    .unwrap()
                    .module = "other".into()
            }
            "wrong-scope" => {
                altered.facts[1]
                    .attributes
                    .source_origin
                    .as_mut()
                    .unwrap()
                    .scope = "TEST".into()
            }
            "wrong-world" => altered.facts[0].owner.world = "other-world".into(),
            "binary-only" => {
                altered.facts[1]
                    .attributes
                    .remove_wire_field("source_origin");
            }
            "missing-producer" => {
                altered.facts.remove(0);
            }
            "modeled-only" => altered.facts[0].origin = "lombok_model".into(),
            "ambiguous" => {
                let mut duplicate = altered.facts[0].clone();
                duplicate.id = "duplicate".into();
                altered.facts.push(duplicate);
            }
            _ => unreachable!(),
        }
        assert!(
            run(&altered, &request, &|_| bail!(
                "must not read unproven source"
            ))
            .is_err(),
            "{change}"
        );
    }
}
#[test]
fn upstream_search_selection_matches_multiple_globs_with_literal_separators() {
    let mut reader = navigation_fixture();
    let template = reader.revision.manifest.files[0].clone();
    reader.revision.manifest.files = [
        "src/A1.java",
        "src/main/java/A2.java",
        "docs/README.md",
        "docs/sub/README.md",
        "src/main/A.java",
        "",
    ]
    .into_iter()
    .map(|path| SourceUnit {
        path: path.into(),
        ..template.clone()
    })
    .collect();
    let request = OperationArgs {
        operation: codeana_model::Operation::SearchCode,
        paths: vec!["src/**/A?.java".into(), "docs/*.md".into()],
        ..Default::default()
    };
    preflight(&request).unwrap();
    let selected = selector_filter(
        &reader,
        &CompiledQuery::compile(request.clone()).unwrap().selection,
    )
    .unwrap();
    assert_eq!(
        selected.sources,
        vec!["docs/README.md", "src/A1.java", "src/main/java/A2.java"]
    );
}
#[test]
fn upstream_search_selection_owns_paths_and_rejects_invalid_patterns() {
    let mut paths = vec!["src/**/A.java".to_owned()];
    let request = OperationArgs {
        operation: codeana_model::Operation::SearchCode,
        paths: paths.clone(),
        ..Default::default()
    };
    paths.clear();
    assert_eq!(request.paths, vec!["src/**/A.java"]);
    preflight(&request).unwrap();
    let mut reader = navigation_fixture();
    reader.revision.manifest.files[0].path = "src/main/A.java".into();
    assert_eq!(
        selector_filter(
            &reader,
            &CompiledQuery::compile(request.clone()).unwrap().selection
        )
        .unwrap()
        .sources,
        vec!["src/main/A.java"]
    );
    assert_eq!(
        serde_json::to_value(request.clone()).unwrap(),
        serde_json::to_value(&request).unwrap()
    );
    for invalid in [
        "",
        "/absolute.java",
        "src/../A.java",
        "src//A.java",
        "src\\A.java",
    ] {
        assert!(
            preflight(&OperationArgs {
                paths: vec![invalid.into()],
                ..request.clone()
            })
            .is_err(),
            "{invalid}"
        );
    }
}

#[test]
fn missing_public_ids_do_not_rebind_to_a_display_name() {
    for selector in [
        format!("call-site:{}", "a".repeat(64)),
        format!("rust_{}", "b".repeat(64)),
    ] {
        let mut reader = navigation_fixture();
        reader.facts[0].name = selector.clone();
        let request = OperationArgs {
            operation: Operation::Resolve,
            selector,
            ..Default::default()
        };
        let error = run(&reader, &request, &|_| panic!("no source")).unwrap_err();
        assert_eq!(
            error.downcast_ref::<DomainError>().unwrap().code,
            ErrorCode::SymbolNotFound
        );
    }
}

#[test]
fn identity_stream_works_without_a_persistent_navigation_index() -> Result<()> {
    let graph = navigation_fixture();
    let mut ids = Vec::new();
    graph.visit_symbol_ids("call", &FactFilter::default(), &mut |batch| {
        ids.extend(batch);
        true
    })?;
    assert_eq!(ids, ["callee", "caller"]);
    assert_eq!(graph.reference_width()?, 0);
    assert!(graph.entity_names(&["caller"])?.is_empty());
    assert_eq!(
        graph.reference_id("abcdef01").unwrap_err().code,
        ErrorCode::SymbolNotFound
    );
    Ok(())
}

#[test]
fn location_candidates_keep_ties_and_exclude_the_end_column() -> Result<()> {
    let mut graph = navigation_fixture();
    for (row, (start, end)) in graph.facts[1..3].iter_mut().zip([(1, 12), (4, 9)]) {
        row.attributes.declaration_range =
            serde_json::from_value::<codeana_model::SourceRange>(json!({
                "begin_line":1,"begin_column":start,"end_line":1,"end_column":end
            }))?
            .into();
    }
    let at = |graph: &MemoryReader, selector: &str| {
        position_candidates(graph, &FactFilter::default(), selector)
    };
    assert!(at(&graph, "x.java:1")?.is_none());
    assert!(at(&graph, "a/Api.java:1")?.unwrap().is_empty());
    assert_eq!(at(&graph, "b/Api.java:1")?.unwrap().len(), 2);
    assert_eq!(at(&graph, "b/Api.java:1:4")?.unwrap()[0].id.as_str(), "end");
    assert_eq!(
        at(&graph, "b/Api.java:1:9")?.unwrap()[0].id.as_str(),
        "callee"
    );
    assert!(at(&graph, "b/Api.java:1:12")?.unwrap().is_empty());
    let resolve = |selector: &str| {
        resolve_scoped(
            &graph,
            &Selection {
                selector: selector.into(),
                ..Default::default()
            },
            false,
        )
    };
    assert_eq!(resolve("b/Api.java:1:4")?[0].id.as_str(), "end");
    assert!(resolve("missing.qualified").is_err());
    graph.facts[1].attributes = graph.facts[2].attributes.clone();
    assert_eq!(at(&graph, "b/Api.java:1:4")?.unwrap().len(), 2);
    Ok(())
}
