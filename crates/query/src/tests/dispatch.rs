use super::*;

#[test]
fn wide_dispatch_uses_batched_adjacency_and_method_reads() {
    use std::cell::Cell;
    struct Counted {
        inner: MemoryReader,
        reads: Cell<usize>,
    }
    impl SourceContext for Counted {
        fn manifest(&self) -> &Manifest {
            self.inner.manifest()
        }
        fn revision(&self) -> &Revision {
            self.inner.revision()
        }
    }
    impl GraphAccess for Counted {
        fn scan(
            &self,
            filter: &FactFilter,
            after: &str,
            limit: usize,
        ) -> std::result::Result<Vec<Fact>, DomainError> {
            self.inner.scan(filter, after, limit)
        }

        fn scan_symbols(
            &self,
            text: &str,
            filter: &FactFilter,
            after: &str,
            limit: usize,
        ) -> std::result::Result<Vec<Fact>, DomainError> {
            self.inner.scan_symbols(text, filter, after, limit)
        }

        fn select(&self, filter: &FactFilter) -> std::result::Result<Vec<Fact>, DomainError> {
            assert!(
                filter.ids.len() <= 500
                    && filter.parents.len() <= 500
                    && filter.declaring_owners.len() <= 500
                    && filter.targets.len() <= 500
            );
            self.reads.set(self.reads.get() + 1);
            self.inner.select(filter)
        }
    }
    impl AnnotationReader for Counted {}
    impl OverviewReader for Counted {}
    impl DependencyReader for Counted {}
    let mut inner = hierarchy_fixture();
    inner.facts.retain(|fact| fact.id == "api");
    let template = inner.facts[0].clone();
    let mut root_method = template.clone();
    root_method.id = "api#run()".into();
    root_method.signature = root_method.id.to_string();
    root_method.declaring_owner = "api".into();
    root_method.attributes = serde_json::from_value(
        json!({"language":"java","element_kind":"METHOD","modifiers":["abstract"]}),
    )
    .unwrap();
    inner.facts.push(root_method.clone());
    for number in 0..1200 {
        let mut class = template.clone();
        class.id = format!("impl{number}").into();
        class.signature = class.id.to_string();
        class.attributes = serde_json::from_value(
            json!({"language":"java","element_kind":"CLASS","modifiers":[]}),
        )
        .unwrap();
        let mut method = root_method.clone();
        method.id = format!("{}#run()", class.id).into();
        method.signature = method.id.to_string();
        method.lexical_parent = class.id.to_string();
        method.declaring_owner = class.id.to_string();
        method
            .attributes
            .set_wire_field("modifiers".into(), json!([]));
        let mut type_edge = class.clone();
        type_edge.id = format!("type{number}").into();
        type_edge.kind = FactKind::Relation;
        type_edge.source_id = class.id.to_string();
        type_edge.target = "api".into();
        type_edge.relation = "implements".into();
        let mut override_edge = type_edge.clone();
        override_edge.id = format!("override{number}").into();
        override_edge.source_id = method.id.to_string();
        override_edge.target = "api#run()".into();
        override_edge.relation = "overrides".into();
        inner
            .facts
            .extend([class, method, type_edge, override_edge]);
    }
    let mut site = template.clone();
    site.id = "site".into();
    site.kind = FactKind::CallSite;
    site.attributes =
        serde_json::from_value(json!({"language":"java","mechanism":"invoke"})).unwrap();
    let mut binding = site.clone();
    binding.id = "binding".into();
    binding.kind = FactKind::CallTarget;
    binding.call_site = "site".into();
    binding.target = "api#run()".into();
    inner.facts.extend([site, binding]);
    let reader = Counted {
        inner,
        reads: Cell::new(0),
    };
    let output = run(
        &reader,
        &OperationArgs {
            operation: codeana_model::Operation::Dispatch,
            selector: "site".into(),
            depth: 4,
            ..Default::default()
        },
        &|_| bail!("no source"),
    )
    .unwrap();
    assert_eq!(output.records.len(), 1201);
    assert!(output.evidence.enumeration);
    assert!(
        reader.reads.get() < 60,
        "{} reads for 1200 types",
        reader.reads.get()
    );
}
#[test]
fn dispatch_respects_receiver_types_and_skips_abstract_override_candidates() {
    let mut reader = hierarchy_fixture();
    reader.facts.retain(|fact| fact.id != "e4");
    for owner in ["api", "abstract", "concrete", "final"] {
        let mut method = reader
            .facts
            .iter()
            .find(|fact| fact.id == owner)
            .unwrap()
            .clone();
        method.id = format!("{owner}#run()").into();
        method.signature = method.id.to_string();
        method.lexical_parent = owner.into();
        method.declaring_owner = owner.into();
        method
            .attributes
            .set_wire_field("element_kind".into(), json!("METHOD"));
        method
            .attributes
            .set_wire_field("entity_kind".into(), json!("callable"));
        method.attributes.set_wire_field(
            "modifiers".into(),
            if matches!(owner, "api" | "abstract") {
                json!(["abstract"])
            } else {
                json!([])
            },
        );
        reader.facts.push(method);
    }
    for (child, parent) in [
        ("abstract", "api"),
        ("concrete", "abstract"),
        ("final", "concrete"),
    ] {
        let mut edge = reader.facts[0].clone();
        edge.id = format!("override:{child}").into();
        edge.kind = FactKind::Relation;
        edge.source_id = format!("{child}#run()");
        edge.target = format!("{parent}#run()");
        edge.relation = "overrides".into();
        reader.facts.push(edge);
    }
    let mut site = reader.facts[0].clone();
    site.id = "runtime-site".into();
    site.kind = FactKind::CallSite;
    site.attributes
        .set_wire_field("receiver_static_type".into(), json!("final"));
    site.attributes
        .set_wire_field("mechanism".into(), json!("invoke"));
    reader.facts.push(site.clone());
    site.id = "runtime-binding".into();
    site.kind = FactKind::CallTarget;
    site.call_site = "runtime-site".into();
    site.target = "api#run()".into();
    reader.facts.push(site);
    let result = run(
        &reader,
        &OperationArgs {
            operation: codeana_model::Operation::Dispatch,
            selector: "runtime-site".into(),
            depth: 8,
            ..Default::default()
        },
        &|_| bail!("no source"),
    )
    .unwrap();
    assert_eq!(
        result
            .records
            .iter()
            .map(|row| row.wire().unwrap()["target"].as_str().unwrap().to_owned())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["api#run()".to_owned(), "final#run()".to_owned()])
    );
    let candidate = result
        .records
        .iter()
        .find(|row| row.wire().unwrap()["target"] == "final#run()")
        .unwrap();
    assert_eq!(candidate.wire().unwrap()["possible"], true);
    assert_eq!(candidate.wire().unwrap()["algorithm"], "CHA");
    assert_eq!(
        candidate.wire().unwrap()["proof"],
        json!([
            "runtime-binding",
            "override:abstract",
            "override:concrete",
            "override:final"
        ])
    );
    assert_eq!(candidate.wire().unwrap()["type_proof"], json!([]));
}
#[test]
fn language_capabilities_never_default_to_java() {
    for language in [
        None,
        Some("future"),
        Some("rust"),
        Some("python"),
        Some("go"),
    ] {
        let mut reader = navigation_fixture();
        for fact in &mut reader.facts {
            fact.attributes.language = language
                .map(str::to_owned)
                .map(Field::Value)
                .unwrap_or(Field::Missing);
            // Deliberately Java-looking modifiers must not select Java semantics.
            fact.attributes.element_kind = "CLASS".to_owned().into();
        }
        let request = OperationArgs {
            operation: Operation::Dispatch,
            selector: "site1".into(),
            ..Default::default()
        };
        if let Some(language @ ("rust" | "python" | "go")) = language {
            let result = run(&reader, &request, &|_| bail!("no source")).unwrap();
            let row = result.records[0].wire().unwrap();
            assert_eq!(
                row["algorithm"],
                match language {
                    "rust" => "rust-analyzer-static",
                    "go" => "go-types-static",
                    "python" => "pyrefly-static",
                    _ => unreachable!(),
                }
            );
            assert_eq!(row["possible"], false);
            let err = run(
                &reader,
                &OperationArgs {
                    algorithm: DispatchAlgorithm::Cha,
                    ..request
                },
                &|_| bail!("no source"),
            )
            .unwrap_err();
            assert!(
                err.to_string()
                    .contains(&format!("{}_CHA_UNSUPPORTED", language.to_uppercase()))
            );
        } else {
            assert!(
                run(&reader, &request, &|_| bail!("no source"))
                    .unwrap_err()
                    .to_string()
                    .contains("LANGUAGE_QUERY_CAPABILITY_UNSUPPORTED")
            );
        }
        for operation in [Operation::RuntimeImplementations, Operation::Annotations] {
            assert!(
                run(
                    &reader,
                    &OperationArgs {
                        operation,
                        selector: "caller".into(),
                        ..Default::default()
                    },
                    &|_| bail!("no source")
                )
                .is_err()
            );
        }
        assert_eq!(
            crate::hierarchy::instantiability(&reader.facts[0]).0,
            "unknown"
        );
        // Generic recorded references remain readable even without a language policy.
        assert!(
            run(
                &reader,
                &OperationArgs {
                    operation: Operation::Resolve,
                    selector: "caller".into(),
                    ..Default::default()
                },
                &|_| bail!("no source")
            )
            .is_ok()
        );
    }
}
#[test]
fn java_dispatch_does_not_interpret_foreign_or_untyped_declarations() {
    for language in [
        None,
        Some("future"),
        Some("rust"),
        Some("python"),
        Some("go"),
    ] {
        let mut reader = navigation_fixture();
        let target = reader.facts.iter_mut().find(|f| f.id == "callee").unwrap();
        target.attributes.language = language
            .map(str::to_owned)
            .map(Field::Value)
            .unwrap_or(Field::Null);
        target.attributes.element_kind = "METHOD".to_owned().into();
        let error = run(
            &reader,
            &OperationArgs {
                operation: Operation::Dispatch,
                selector: "site1".into(),
                ..Default::default()
            },
            &|_| bail!("no source"),
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("LANGUAGE_QUERY_CAPABILITY_UNSUPPORTED")
        );
    }
}
#[test]
fn static_dispatch_keeps_partial_binding_evidence_and_exact_filter() {
    for language in ["rust", "python", "javascript", "typescript"] {
        let mut reader = navigation_fixture();
        for fact in &mut reader.facts {
            fact.attributes.language = language.to_owned().into();
        }
        let binding = reader
            .facts
            .iter_mut()
            .find(|f| f.id == "binding1")
            .unwrap();
        binding.status = "unresolved".into();
        binding.declaration_resolved = false;
        let request = OperationArgs {
            operation: Operation::Dispatch,
            selector: "site1".into(),
            ..Default::default()
        };
        let output = run(&reader, &request, &|_| bail!("no source")).unwrap();
        assert!(!output.evidence.semantic);
        assert!(
            output
                .evidence
                .reasons
                .iter()
                .any(|r| r == &format!("{language}_partial_binding:binding1"))
        );
        assert_eq!(output.records[0].wire().unwrap()["possible"], true);
        assert!(
            run(
                &reader,
                &OperationArgs {
                    algorithm: DispatchAlgorithm::Exact,
                    ..request
                },
                &|_| bail!("no source")
            )
            .unwrap()
            .records
            .is_empty()
        );
    }
}
#[test]
fn unresolved_call_is_not_a_confirmed_candidate() {
    let owner = json!({"world":"world","producer":"mock","kind":"source","id":"x"});
    let fact = |id: &str, kind: &str, parent: &str, status: &str| {
        serde_json::from_value::<Fact>(json!({"id":id,"kind":kind,"attributes":{"language":"java"},"owner":owner,"origin":"mock",(match kind {"call_site"=>"caller","call_target"=>"call_site","declaration"=>"lexical_parent","facet"=>"subject",_=>"source_id"}):parent,"status":status})).unwrap()
    };
    let reader = MemoryReader {
        revision: Revision {
            archive: Default::default(),
            unit_ownership: None,
            id: "rev".into(),
            target: "t".into(),
            project: "p".into(),
            checkout: "c".into(),
            manifest: Manifest::default(),
            profile: "profile".into(),
            producer: "mock".into(),
            created: 0,
        },
        facts: vec![
            fact("main", "declaration", "", ""),
            fact("site", "call_site", "main", "unresolved"),
            fact("binding", "call_target", "site", "unresolved"),
        ],
    };
    let calls = run(
        &reader,
        &OperationArgs {
            operation: codeana_model::Operation::Calls,
            selector: "main".into(),
            ..Default::default()
        },
        &|_| bail!("no source"),
    )
    .unwrap();
    assert!(calls.records.is_empty());
    assert!(!calls.evidence.semantic);
    let dispatch = run(
        &reader,
        &OperationArgs {
            operation: codeana_model::Operation::Dispatch,
            selector: "site".into(),
            ..Default::default()
        },
        &|_| bail!("no source"),
    )
    .unwrap();
    assert_eq!(dispatch.records[0].wire().unwrap()["possible"], false);
    assert!(!dispatch.evidence.semantic);
}
#[test]
fn possible_candidates_are_explained_and_excluded_from_confirmed_calls() {
    let owner = json!({"world":"world","producer":"javac","kind":"context","id":"ctx"});
    let make = |value| {
        let mut fact = serde_json::from_value::<Fact>(value).unwrap();
        fact.attributes.language = "java".to_owned().into();
        fact
    };
    let mut reader = MemoryReader {
        revision: Revision {
            archive: Default::default(),
            unit_ownership: None,
            id: "rev".into(),
            target: "t".into(),
            project: "p".into(),
            checkout: "c".into(),
            manifest: Manifest::default(),
            profile: "p".into(),
            producer: "javac".into(),
            created: 0,
        },
        facts: vec![
            make(json!({"id":"caller","kind":"declaration","owner":owner,"signature":"Use#run()"})),
            make(
                json!({"id":"reflected","kind":"declaration","owner":owner,"signature":"Target#work()"}),
            ),
            make(json!({"id":"site","kind":"call_site","owner":owner,"caller":"caller"})),
            make(
                json!({"id":"possible","kind":"call_target","owner":owner,"call_site":"site","target":"reflected",
                "status":"possible","origin":"reflection_model","declaration_resolved":false,"evidence_complete":false,
                "attributes":{"via":"reflection","call_kind":"REFLECTION","operation":"METHOD_INVOKE"}}),
            ),
        ],
    };
    let calls = run(
        &reader,
        &OperationArgs {
            operation: codeana_model::Operation::Calls,
            selector: "caller".into(),
            ..Default::default()
        },
        &|_| bail!("no source"),
    )
    .unwrap();
    assert!(calls.records.is_empty());
    assert!(!calls.evidence.semantic);
    let dispatch = run(
        &reader,
        &OperationArgs {
            operation: codeana_model::Operation::Dispatch,
            selector: "site".into(),
            ..Default::default()
        },
        &|_| bail!("no source"),
    )
    .unwrap();
    assert_eq!(dispatch.records.len(), 1);
    assert_eq!(
        dispatch.records[0].wire().unwrap()["binding_origin"],
        "reflection_model"
    );
    assert_eq!(dispatch.records[0].wire().unwrap()["basis"], "REFLECTION");
    assert_eq!(
        dispatch.records[0].wire().unwrap()["operation"],
        "METHOD_INVOKE"
    );
    assert_eq!(dispatch.records[0].wire().unwrap()["possible"], true);
    assert!(
        dispatch
            .evidence
            .reasons
            .contains(&"reflection_lookup_candidate:possible".into())
    );
    for origin in ["lombok_model", "source_recovery", "binary_recovery"] {
        let candidate = reader.facts.last_mut().unwrap();
        candidate.origin = origin.into();
        candidate.declaration_resolved = origin != "lombok_model";
        candidate.attributes = serde_json::from_value(
            json!({"recovery_input":"modeled_expression","recovery_phase":1}),
        )
        .unwrap();
        let calls = run(
            &reader,
            &OperationArgs {
                operation: codeana_model::Operation::Calls,
                selector: "caller".into(),
                ..Default::default()
            },
            &|_| bail!("no source"),
        )
        .unwrap();
        assert!(calls.records.is_empty());
        assert!(!calls.evidence.semantic);
        let dispatch = run(
            &reader,
            &OperationArgs {
                operation: codeana_model::Operation::Dispatch,
                selector: "site".into(),
                ..Default::default()
            },
            &|_| bail!("no source"),
        )
        .unwrap();
        assert_eq!(
            dispatch.records[0].wire().unwrap()["binding_origin"],
            origin
        );
        assert_eq!(
            dispatch.records[0].wire().unwrap()["basis"],
            "modeled_expression"
        );
        assert_eq!(dispatch.records[0].wire().unwrap()["recovery_phase"], 1);
        assert_eq!(dispatch.records[0].wire().unwrap()["possible"], true);
        assert!(!dispatch.evidence.semantic);
    }
}
#[test]
fn dispatch_distinguishes_exact_and_open_world_targets() {
    let owner = json!({"world":"world","producer":"javac","kind":"source","id":"A.java"});
    let make = |value| {
        let mut fact = serde_json::from_value::<Fact>(value).unwrap();
        fact.attributes.language = "java".to_owned().into();
        fact
    };
    let revision = Revision {
        archive: Default::default(),
        unit_ownership: None,
        id: "rev".into(),
        target: "t".into(),
        project: "p".into(),
        checkout: "c".into(),
        manifest: Manifest::default(),
        profile: "p".into(),
        producer: "javac".into(),
        created: 0,
    };
    let mut facts = vec![
        make(
            json!({"id":"site","kind":"call_site","owner":owner,"origin":"javac","status":"resolved","attributes":{"language":"java","mechanism":"invoke"}}),
        ),
        make(
            json!({"id":"binding","kind":"call_target","owner":owner,"origin":"javac","call_site":"site","target":"method","status":"resolved","declaration_resolved":true,"evidence_complete":true}),
        ),
        make(
            json!({"id":"method","kind":"declaration","owner":owner,"origin":"javac","declaring_owner":"class","signature":"Class#run()","attributes":{"language":"java","element_kind":"METHOD","modifiers":["static"]}}),
        ),
        make(
            json!({"id":"class","kind":"declaration","owner":owner,"origin":"javac","attributes":{"language":"java","element_kind":"CLASS","modifiers":[]}}),
        ),
        make(
            json!({"id":"child","kind":"declaration","owner":owner,"origin":"javac","declaring_owner":"child-class","signature":"Child#run()","attributes":{"language":"java","element_kind":"METHOD","modifiers":[]}}),
        ),
        make(
            json!({"id":"edge","kind":"relation","owner":owner,"origin":"javac","source_id":"child","target":"method","relation":"overrides"}),
        ),
        make(
            json!({"id":"child-class","kind":"declaration","owner":owner,"attributes":{"language":"java","element_kind":"CLASS","modifiers":[]}}),
        ),
        make(
            json!({"id":"type-edge","kind":"relation","owner":owner,"source_id":"child-class","target":"class","relation":"extends","evidence_complete":true,"declaration_resolved":true}),
        ),
    ];
    let request = OperationArgs {
        operation: codeana_model::Operation::Dispatch,
        selector: "site".into(),
        ..Default::default()
    };
    let exact = run(
        &MemoryReader {
            revision: revision.clone(),
            facts: facts.clone(),
        },
        &request,
        &|_| bail!("no source"),
    )
    .unwrap();
    assert_eq!(exact.records.len(), 1);
    assert_eq!(exact.records[0].wire().unwrap()["possible"], false);
    assert!(exact.evidence.semantic);
    facts[2]
        .attributes
        .set_wire_field("modifiers".into(), json!([]));
    // A receiver spelling may be missing or shared by two declarations in this world.
    // Neither case authorizes falling back to the bound method's entire subtype tree.
    for (name, reason) in [
        ("Missing", "dispatch_receiver_unresolved"),
        ("Duplicate", "dispatch_receiver_ambiguous"),
    ] {
        let mut scoped = facts.clone();
        scoped[0].attributes.receiver_static_type = Field::Value(name.into());
        scoped[3].signature = "Duplicate".into();
        scoped[6].signature = "Duplicate".into();
        let out = run(
            &MemoryReader {
                revision: revision.clone(),
                facts: scoped,
            },
            &request,
            &|_| bail!("no source"),
        )
        .unwrap();
        let [Record::Dispatch(binding)] = out.records.as_slice() else {
            panic!("{out:?}")
        };
        assert_eq!(binding.target.as_deref(), Some("method"));
        assert_eq!(
            binding.site_evidence.as_ref().unwrap().reason.as_deref(),
            Some(reason)
        );
        assert!(!out.evidence.semantic);
    }
    for issue in ["owner_unresolved", "owner_ambiguous"] {
        let mut broken = facts.clone();
        broken[2].declaring_owner = if issue == "owner_unresolved" {
            "method".into()
        } else {
            String::new()
        };
        broken[2].lexical_parent = "class".into();
        if issue == "owner_ambiguous" {
            broken[2].attributes.owner_issue = Field::Value(issue.into());
        }
        let out = run(
            &MemoryReader {
                revision: revision.clone(),
                facts: broken,
            },
            &request,
            &|_| bail!("no source"),
        )
        .unwrap();
        assert!(!out.evidence.semantic);
        let [Record::Dispatch(binding)] = out.records.as_slice() else {
            panic!("{out:?}")
        };
        assert_eq!(binding.target.as_deref(), Some("method"));
        assert_eq!(
            binding.site_evidence.as_ref().unwrap().reason.as_deref(),
            Some(issue)
        );
    }
    let virtual_call = run(&MemoryReader { revision, facts }, &request, &|_| {
        bail!("no source")
    })
    .unwrap();
    assert_eq!(virtual_call.records.len(), 2);
    assert!(
        virtual_call
            .records
            .iter()
            .all(|record| record.wire().unwrap()["possible"] == true)
    );
    assert!(!virtual_call.evidence.semantic);
}

#[test]
fn wiring_requires_matching_field_and_bean_in_the_same_world() {
    let mut reader = navigation_fixture();
    let mut site = reader.facts[3].clone();
    let lookup = |reader: &MemoryReader, site: &Fact| {
        crate::java_dispatch::wiring::lookup(reader, site, &BTreeMap::new()).unwrap()
    };
    site.attributes.receiver_field = Field::Value("missing".into());
    assert!(lookup(&reader, &site).is_empty());
    site.attributes.receiver_field = Field::Value("owner#field".into());
    assert!(lookup(&reader, &site).is_empty());
    reader.facts[0].signature = "owner".into();
    let mut member = reader.facts[0].clone();
    member.id = "opaque-member".into();
    member.signature = "owner#field".into();
    member.attributes.element_kind = Field::Value("FIELD".into());
    reader.facts.push(member);
    assert!(lookup(&reader, &site).is_empty());
    reader.facts.last_mut().unwrap().declaring_owner = "caller".into();
    let mut wire = reader.facts[0].clone();
    wire.kind = FactKind::Relation;
    wire.id = "wire".into();
    wire.source_id = "caller".into();
    wire.target = "implementation".into();
    wire.relation = "wires_possible".into();
    wire.attributes.injection_point = Field::Value("owner#field".into());
    wire.attributes.qualifier = Field::Value("preferred".into());
    let mut definition = wire.clone();
    definition.source_id = "bean".into();
    definition.id = "definition".into();
    definition.relation = "defined_by".into();
    let mut bean = reader.facts[1].clone();
    bean.id = "bean".into();
    bean.attributes.qualifier = Field::Value("preferred".into());
    reader.facts.extend([wire, definition, bean]);
    assert!(
        lookup(&reader, &site)["implementation"][0]
            .matching_bean
            .is_none()
    );
    reader.facts.last_mut().unwrap().owner.world = site.owner.world.clone();
    assert_eq!(
        lookup(&reader, &site)["implementation"][0]
            .matching_bean
            .as_deref(),
        Some("bean")
    );
}
