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
