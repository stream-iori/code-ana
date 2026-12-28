use super::*;
use crate::command::COMPILES;
use codeana_model::ResourceLimits;

#[test]
fn typed_pipeline_can_resolve_call_endpoint_then_read_source() {
    let reader = navigation_fixture();
    let request = OperationArgs {
        operation: Operation::Pipeline,
        stages: vec![
            Stage {
                operation: Operation::Calls,
                selector: "caller".into(),
                ..Default::default()
            },
            Stage {
                operation: Operation::Resolve,
                endpoint: Endpoint::Callee,
                ..Default::default()
            },
            Stage {
                operation: Operation::Source,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    COMPILES.with(|n| n.set(0));
    let plan = CompiledQuery::compile(request).unwrap();
    assert_eq!(COMPILES.with(|n| n.get()), 4);
    let output = plan
        .execute(
            &reader,
            source::SourceSession::new(source::Input::Raw(&|_| Ok(b"class Api {}".to_vec()))),
        )
        .unwrap();
    assert_eq!(COMPILES.with(|n| n.get()), 4);
    assert_eq!(output.records.len(), 2);
    let link = output.records[1].wire().unwrap();
    assert_eq!(link["input_rows"], json!([1, 1]));
    assert_eq!(link["call_site"], "site1");
    assert_eq!(
        link["fragment"],
        output.records[0].wire().unwrap()["fragment"]
    );
    assert_eq!(output.records[0].wire().unwrap()["path"], "b/Api.java");
    assert_eq!(output.records[0].wire().unwrap()["text"], "class Api {}");
}
#[test]
fn trace_returns_a_bounded_start_to_target_path() {
    let reader = navigation_fixture();
    let output = run(
        &reader,
        &OperationArgs {
            operation: codeana_model::Operation::Trace,
            selector: "caller".into(),
            target: "end".into(),
            depth: 3,
            ..Default::default()
        },
        &|_| bail!("no source"),
    )
    .unwrap();
    assert_eq!(output.records.len(), 1);
    assert_eq!(
        output.records[0].wire().unwrap()["nodes"],
        json!(["caller", "callee", "end"])
    );
    assert_eq!(
        output.records[0].wire().unwrap()["hops"][0]["sites"],
        json!(["site1"])
    );
    let unreachable = run(
        &reader,
        &OperationArgs {
            operation: codeana_model::Operation::Trace,
            selector: "end".into(),
            target: "caller".into(),
            depth: 3,
            ..Default::default()
        },
        &|_| bail!("no source"),
    )
    .unwrap();
    assert!(unreachable.records.is_empty());
    assert!(unreachable.evidence.enumeration);
    let limited = run(
        &reader,
        &OperationArgs {
            operation: codeana_model::Operation::Trace,
            selector: "caller".into(),
            target: "end".into(),
            depth: 1,
            ..Default::default()
        },
        &|_| bail!("no source"),
    )
    .unwrap();
    assert!(limited.records.is_empty());
    assert!(!limited.evidence.enumeration);
}
#[test]
fn pipeline_record_limit_retains_only_final_stage_records() {
    let mut reader = navigation_fixture();
    let seed = reader.facts[0].clone();
    reader.facts = (0..10001)
        .map(|n| {
            let mut f = seed.clone();
            f.id = format!("item-{n:05}").into();
            f.name = "same".into();
            f
        })
        .collect();
    let request = OperationArgs {
        operation: Operation::Pipeline,
        stages: vec![Stage {
            operation: Operation::SearchCode,
            selector: "same".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let output = run(&reader, &request, &|_| bail!("no source")).unwrap();
    assert_eq!(output.records.len(), 10000);
    assert!(!output.evidence.enumeration);
    assert!(
        output
            .evidence
            .limits
            .iter()
            .any(|limit| limit == "records")
    );
}
struct Metered<'a> {
    inner: &'a MemoryReader,
    budget: ResourceBudget,
}
impl SourceContext for Metered<'_> {
    fn manifest(&self) -> &Manifest {
        self.inner.manifest()
    }
    fn revision(&self) -> &Revision {
        self.inner.revision()
    }
    fn resource_budget(&self) -> Option<&ResourceBudget> {
        Some(&self.budget)
    }
}
impl GraphAccess for Metered<'_> {
    fn select(&self, f: &FactFilter) -> std::result::Result<Vec<Fact>, DomainError> {
        self.charge(1, 0)?;
        self.inner.select(f)
    }
    fn scan(
        &self,
        f: &FactFilter,
        after: &str,
        limit: usize,
    ) -> std::result::Result<Vec<Fact>, DomainError> {
        self.charge(1, 0)?;
        self.inner.scan(f, after, limit)
    }
    fn scan_symbols(
        &self,
        text: &str,
        f: &FactFilter,
        after: &str,
        limit: usize,
    ) -> std::result::Result<Vec<Fact>, DomainError> {
        self.charge(1, 0)?;
        self.inner.scan_symbols(text, f, after, limit)
    }
}
impl AnnotationReader for Metered<'_> {}
impl OverviewReader for Metered<'_> {}
impl DependencyReader for Metered<'_> {}

#[test]
fn pipeline_budget_is_shared_and_cannot_publish_intermediate_entities() {
    let inner = navigation_fixture();
    let budget = ResourceBudget::new(ResourceLimits {
        max_work: 3,
        max_payload_bytes: 100000,
    });
    let reader = Metered {
        inner: &inner,
        budget: budget.clone(),
    };
    let request = OperationArgs {
        operation: Operation::Pipeline,
        stages: vec![
            Stage {
                operation: Operation::Resolve,
                selector: "caller".into(),
                ..Default::default()
            },
            Stage {
                operation: Operation::Source,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let out = run(&reader, &request, &|_| {
        panic!("no source read after exhausted upstream")
    })
    .unwrap();
    assert!(out.records.is_empty());
    assert!(!out.evidence.enumeration);
    assert_eq!(
        out.evidence.resource_usage.unwrap().work,
        budget.usage().work
    );
}
#[test]
fn relation_options_are_rejected_before_resolving_any_stage() {
    let invalid = OperationArgs {
        operation: Operation::TypeRelations,
        selector: "missing".into(),
        relation: "overrides".into(),
        ..Default::default()
    };
    let error = preflight(&invalid).unwrap_err();
    assert_eq!(
        error.downcast_ref::<DomainError>().unwrap().code,
        ErrorCode::HierarchyRelationInvalid
    );
    let pipeline = OperationArgs {
        operation: Operation::Pipeline,
        stages: vec![
            Stage {
                operation: Operation::Resolve,
                selector: "missing".into(),
                ..Default::default()
            },
            Stage {
                operation: invalid.operation,
                relation: invalid.relation,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let error = preflight(&pipeline).unwrap_err();
    assert_eq!(error.downcast_ref::<PipelineStageIndex>().unwrap().0, 1);
    assert_eq!(
        error.downcast_ref::<DomainError>().unwrap().code,
        ErrorCode::HierarchyRelationInvalid
    );
}

#[test]
fn invalid_pipeline_fails_before_read() {
    let r = OperationArgs {
        operation: codeana_model::Operation::Pipeline,
        stages: vec![
            Stage {
                operation: codeana_model::Operation::Source,
                selector: "a".into(),
                ..Default::default()
            },
            Stage {
                operation: codeana_model::Operation::Calls,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    assert!(preflight(&r).is_err());
}

#[test]
fn source_scopes_reject_unsafe_expansions_before_loading_text() {
    let mut reader = navigation_fixture();
    let mut request = OperationArgs {
        operation: Operation::Source,
        selector: "site1".into(),
        owner: true,
        ..Default::default()
    };
    let reject = |reader: &MemoryReader, request: &OperationArgs| {
        let error = run(reader, request, &|_| {
            panic!("invalid scopes must not read bytes")
        })
        .unwrap_err();
        assert!(error.downcast_ref::<DomainError>().is_some());
    };
    for selector in ["caller", "a/Api.java"] {
        request.selector = selector.into();
        reject(&reader, &request);
    }
    request.selector = "site1".into();
    request.after = Some(0);
    reject(&reader, &request);
    request.owner = false;
    request.before = Some(101);
    reject(&reader, &request);
    request.before = None;
    request.after = None;
    request.owner = true;
    for parent in ["", "missing", "callee"] {
        reader.facts[3].caller = parent.into();
        reject(&reader, &request);
    }
    reader.facts[3].caller = "caller".into();
    reader.facts[0].span = None;
    reject(&reader, &request);
    request.owner = false;
    reader.facts[3].span = None;
    reject(&reader, &request);
}

#[test]
fn two_site_ids_sharing_a_fragment_retain_both_origins() {
    let mut reader = navigation_fixture();
    let mut second = reader.facts[3].clone();
    second.id = "sibling".into();
    reader.facts.push(second);
    let request = OperationArgs {
        operation: Operation::Pipeline,
        stages: vec![
            Stage {
                operation: Operation::CallSites,
                selector: "caller".into(),
                ..Default::default()
            },
            Stage {
                operation: Operation::Source,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let out = run(&reader, &request, &|_| Ok(b"class Api {}".to_vec())).unwrap();
    let [
        Record::Source(body),
        Record::SourceLink(a),
        Record::SourceLink(b),
    ] = out.records.as_slice()
    else {
        panic!("{out:?}")
    };
    assert_ne!(a.call_site, b.call_site);
    assert_ne!(a.input_rows, b.input_rows);
    assert!(body.fragment.is_some());
    assert_eq!(a.fragment, body.fragment);
    assert_eq!(b.fragment, body.fragment);
    let limited = run(&reader, &request, &|_| Err(ResourceBudget::error().into())).unwrap();
    assert_eq!(limited.records.len(), 2);
    assert!(limited.records.iter().all(|r|matches!(r,Record::SourceLink(l) if l.reason.is_some() && l.fragment.is_none() && l.next.is_some())));
}

#[test]
fn dispatch_without_an_endpoint_keeps_the_site_and_reason() {
    let mut reader = navigation_fixture();
    reader.facts[4].target.clear();
    reader.facts[4].status = "unresolved".into();
    reader.facts[4].declaration_resolved = false;
    let request = OperationArgs {
        operation: Operation::Pipeline,
        stages: vec![
            Stage {
                operation: Operation::Dispatch,
                selector: "site1".into(),
                ..Default::default()
            },
            Stage {
                operation: Operation::Source,
                endpoint: Endpoint::Target,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let out = run(&reader, &request, &|_| panic!("unbound target")).unwrap();
    assert!(!out.evidence.semantic);
    assert!(
        matches!(out.records.as_slice(),[Record::SourceLink(link)] if link.call_site.as_deref()==Some("site1") && link.reason.is_some() && link.next.is_some())
    );
}

#[test]
fn unbound_site_does_not_inherit_unrelated_file_coverage() {
    let mut reader = navigation_fixture();
    let mut coverage = reader.facts.remove(4);
    coverage.kind = FactKind::Coverage;
    coverage.source = "b/Api.java".into();
    coverage.status = "partial".into();
    coverage.evidence_complete = false;
    reader.facts.push(coverage);
    reader.facts[3].status = "unresolved".into();
    let request = OperationArgs {
        operation: Operation::Pipeline,
        stages: vec![
            Stage {
                operation: Operation::CallSites,
                selector: "caller".into(),
                ..Default::default()
            },
            Stage {
                operation: Operation::Dispatch,
                ..Default::default()
            },
            Stage {
                operation: Operation::Source,
                endpoint: Endpoint::Target,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let out = run(&reader, &request, &|_| panic!("no target")).unwrap();
    assert!(
        out.evidence
            .reasons
            .iter()
            .any(|r| r.starts_with("coverage:b/"))
    );
    let [Record::SourceLink(link)] = out.records.as_slice() else {
        panic!("{out:?}");
    };
    assert_eq!(link.call_site.as_deref(), Some("site1"));
    assert_eq!(link.reason.as_deref(), Some("missing_binding"));
    let site = link.site_evidence.as_ref().unwrap();
    assert_eq!(site.reason, link.reason);
    assert_eq!(
        site.enumeration,
        codeana_model::CandidateEnumeration::Partial
    );
    assert!(!site.binding_complete);
}
