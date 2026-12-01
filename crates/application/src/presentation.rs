//! Agent-facing projection and codecs. Business facts are read from typed records;
//! JSON values below are confined to the presentation boundary and operation display DTOs.
use anyhow::Result;
use codeana_model::*;
use serde::Serialize;
use serde_json::{Map, Value};
use std::{collections::BTreeMap, fmt::Write};

mod compact;

pub fn scalar(value: &str) -> String {
    if value.is_empty()
        || value == "end"
        || value
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\\'))
    {
        serde_json::to_string(value).expect("string encoding")
    } else {
        value.to_owned()
    }
}

// Clean only a known DTO/attributes object. Values inside annotations and
// producer extensions are opaque: keys such as display_name/business_pk may
// themselves be business data there.
fn public_value(mut value: Value, _detail: bool) -> Value {
    if let Value::Object(fields) = &mut value {
        fields.retain(|key, _| {
            !matches!(
                key.as_str(),
                "display_id"
                    | "display_module"
                    | "display_name"
                    | "display_parent"
                    | "display_producer"
                    | "display_relation"
                    | "display_scope"
                    | "display_source"
                    | "display_target"
                    | "display_world"
                    | "call_site_pk"
                    | "comment_pk"
                    | "declaration_pk"
                    | "external_pk"
                    | "file_pk"
                    | "link_pk"
                    | "metadata_pk"
                    | "node_pk"
                    | "owner_pk"
                    | "site_pk"
                    | "string_pk"
                    | "value_pk"
            )
        });
    }
    value
}

fn compact_attributes(value: &mut Value) {
    if let Value::Object(fields) = value {
        // Relational projection aliases are not producer-specific evidence.
        for key in [
            "id",
            "kind",
            "label",
            "language_kind",
            "fact_hash",
            "stable_hash",
            "target_id",
            "fixture_signature",
            "fixture_span",
            "qualified_name",
            "symbol_id",
            "upstream_id",
            "producer_id",
            "provider_id",
            "schema_version",
            "source_file",
            "source_location",
            "source_ordinal",
            "begin_line",
            "begin_column",
            "end_line",
            "end_column",
            "declaration_begin_line",
            "declaration_begin_column",
            "declaration_end_line",
            "declaration_end_column",
            "declaration_source_location",
            "world",
            "module",
            "scope",
            "domain",
            "metadata",
        ] {
            fields.remove(key);
        }
        for key in [
            "declaration_kind",
            "declaration_namespace",
            "declared_modifiers",
            "declaring_type",
            "direct_member",
            "implicit_modifiers",
            "modifiers",
            "namespace",
            "nesting_depth",
            "package",
            "synthetic",
            "type_kind",
            "visibility",
            "binding_resolved",
            "receiver_static_type",
        ] {
            if fields.get(key).is_some_and(Value::is_null) {
                fields.remove(key);
            }
        }
        for key in [
            "package",
            "namespace",
            "receiver_static_type",
            "dispatch",
            "syntax_target",
        ] {
            if fields.get(key).and_then(Value::as_str) == Some("") {
                fields.remove(key);
            }
        }
    }
}

fn declaration_attributes(fact: &Fact) -> Result<Value> {
    declaration_attributes_for(fact.kind, &fact.signature, &fact.attributes)
}
fn declaration_attributes_for(
    kind: FactKind,
    signature: &str,
    attributes: &FactAttributes,
) -> Result<Value> {
    let mut value = public_value(serde_json::to_value(attributes)?, false);
    compact_attributes(&mut value);
    let Value::Object(fields) = &mut value else {
        return Ok(value);
    };
    for key in [
        "source_range",
        "element_kind",
        "entity_kind",
        "language",
        "upstream_producer",
    ] {
        fields.remove(key);
    }
    if kind == FactKind::Declaration
        && attributes
            .language
            .as_ref()
            .is_some_and(|language| language == "java")
    {
        for key in [
            "signature",
            "declaration_kind",
            "declaration_namespace",
            "declaring_type",
            "namespace",
            "package",
            "nesting_depth",
            "direct_member",
            "declared_modifiers",
            "implicit_modifiers",
        ] {
            fields.remove(key);
        }
        // Known Java predicates have an ordinary baseline. Keep nondefault
        // information, and leave unknown producer extensions untouched.
        for (key, modifier) in [
            ("isAbstract", "abstract"),
            ("isStatic", "static"),
            ("isInterface", "interface"),
            ("isConstructor", "constructor"),
        ] {
            if fields.get(key) == Some(&Value::Bool(false))
                || attributes.has_modifier(modifier)
                || attributes.element_kind().eq_ignore_ascii_case(modifier)
            {
                fields.remove(key);
            }
        }
        for key in ["isAccessor", "synthetic"] {
            if fields.get(key) == Some(&Value::Bool(false)) {
                fields.remove(key);
            }
        }
        if fields
            .get("visibility")
            .and_then(Value::as_str)
            .is_some_and(|visibility| attributes.has_modifier(visibility))
        {
            fields.remove("visibility");
        }
        if fields
            .get("type_kind")
            .and_then(Value::as_str)
            .is_some_and(|kind| attributes.element_kind().eq_ignore_ascii_case(kind))
        {
            fields.remove("type_kind");
        }
        if fields.get("binding_resolved") == Some(&Value::Bool(true)) {
            fields.remove("binding_resolved");
        }
        if let Some(Value::Array(parameters)) = fields.get_mut("parameters") {
            // Exact canonical argument types are already in the member selector.
            // Richer generic types (e.g. T versus erased Object) remain explicit.
            if let Some((_, args)) = signature.rsplit_once('(')
                && let Some(args) = args.strip_suffix(')')
            {
                let mut depth = 0usize;
                let mut start = 0;
                let mut types = Vec::new();
                for (i, ch) in args.char_indices() {
                    match ch {
                        '<' => depth += 1,
                        '>' => depth = depth.saturating_sub(1),
                        ',' if depth == 0 => {
                            types.push(args[start..i].trim());
                            start = i + 1;
                        }
                        _ => {}
                    }
                }
                if !args.is_empty() {
                    types.push(args[start..].trim());
                }
                if types.len() == parameters.len() {
                    for (parameter, canonical) in parameters.iter_mut().zip(types) {
                        if let Value::Object(parameter) = parameter
                            && parameter.get("type").and_then(Value::as_str) == Some(canonical)
                        {
                            parameter.remove("type");
                        }
                    }
                }
            }
            if !parameters.is_empty()
                && parameters.iter().all(|p| {
                    p.as_object().is_some_and(|p| {
                        p.len() == 1 && p.get("name").is_some_and(Value::is_string)
                    })
                })
            {
                let names = parameters
                    .iter()
                    .map(|p| scalar(p["name"].as_str().expect("name")))
                    .collect::<Vec<_>>()
                    .join(", ");
                fields.insert("parameter-names".into(), names.into());
                fields.remove("parameters");
            }
        }
        fields.retain(|_, value| !value.as_array().is_some_and(Vec::is_empty));
    }
    Ok(value)
}

pub fn public_record(record: &Record, detail: bool) -> Result<Value> {
    let mut value = public_value(record.wire()?, detail);
    if let Value::Object(fields) = &mut value {
        if let Record::Fact(row) = record {
            fields.remove("metadata");
            fields.insert(
                "attributes".into(),
                public_value(serde_json::to_value(&row.fact.attributes)?, detail),
            );
            if !row.call_targets.is_empty() {
                fields.insert(
                    "call_targets".into(),
                    Value::Array(
                        row.call_targets
                            .iter()
                            .map(|binding| public_record(&Record::from(binding.clone()), detail))
                            .collect::<Result<_>>()?,
                    ),
                );
            }
        }
        if !detail {
            match record {
                Record::Source(_) | Record::Text(_) => {
                    fields.remove("hash");
                }
                Record::Project(_) => {
                    fields.remove("profile");
                }
                Record::Comment(_) => {
                    if let Some(Value::Object(comment)) = fields.get_mut("comment") {
                        comment.remove("body_map");
                    }
                }
                Record::Fact(row) => {
                    fields.insert("attributes".into(), declaration_attributes(&row.fact)?);
                    if let Some(range) = row.fact.attributes.source_range.as_ref() {
                        fields.insert("range".into(), serde_json::to_value(range)?);
                    }
                    if !row.fact.signature.is_empty() {
                        fields.remove("name");
                    }
                    if let Some(Value::Object(owner)) = fields.get_mut("owner") {
                        owner.remove("producer");
                    }
                    if let Some(Value::Object(attrs)) = fields.get_mut("attributes") {
                        attrs.remove("upstream_producer");
                    }
                }
                _ => {}
            }
        }
    }
    Ok(value)
}

pub fn public_operation_record(request: &Request, record: &Record) -> Result<Value> {
    let mut value = public_record(record, request.delivery.detail())?;
    if request.operation == Operation::Report
        && let Some(Value::Array(diagnostics)) = value.get_mut("diagnostics")
    {
        for diagnostic in diagnostics {
            let fact: Fact = serde_json::from_value(diagnostic.clone())?;
            *diagnostic = public_record(&Record::from(fact), request.delivery.detail())?;
        }
    }
    Ok(value)
}
fn primary_extras(kind: FactKind, attributes: &mut Value) -> String {
    let mut extras = String::new();
    if kind == FactKind::Declaration
        && let Value::Object(fields) = attributes
    {
        if fields.get("returnType").is_some_and(Value::is_string)
            && let Some(Value::String(return_type)) = fields.remove("returnType")
        {
            let _ = write!(extras, " -> {}", scalar(&return_type));
        }
        if let Some(Value::Array(modifiers)) = fields.remove("modifiers") {
            let modifiers = modifiers.iter().map(atom).collect::<Vec<_>>().join(" ");
            if !modifiers.is_empty() {
                let _ = write!(extras, " [{modifiers}]");
            }
        }
    }
    extras
}
#[derive(Serialize)]
pub(super) struct ResultFields<'a> {
    execution: ExecutionState,
    assessment: Assessment,
    gate: GateState,
    publication: PublicationState,
    report: &'a ReportState,
    revision: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    manifest: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision_change: Option<&'a RevisionChange>,
    producer: &'a str,
    code: &'a ErrorCode,
    message: &'a str,
    exit_code: i32,
}

impl<'a> From<&'a TaskResult> for ResultFields<'a> {
    fn from(result: &'a TaskResult) -> Self {
        Self {
            execution: result.execution,
            assessment: result.assessment,
            gate: result.gate,
            publication: result.publication,
            report: &result.report,
            revision: &result.revision,
            manifest: result.manifest.as_deref(),
            revision_change: result.revision_change.as_ref(),
            producer: &result.producer,
            code: &result.code,
            message: &result.message,
            exit_code: result.exit_code,
        }
    }
}
#[derive(Serialize)]
pub(super) struct JsonReceipt<'a, R> {
    records: R,
    result: ResultFields<'a>,
    evidence: &'a Evidence,
    delivery: JsonDelivery<'a>,
}
#[derive(Serialize)]
struct JsonDelivery<'a> {
    #[serde(flatten)]
    status: &'a DeliveryStatus,
    cursor: &'a str,
}

pub(super) fn json_receipt<R>(result: &TaskResult, records: R) -> JsonReceipt<'_, R> {
    JsonReceipt {
        records,
        result: result.into(),
        evidence: &result.output.evidence,
        delivery: JsonDelivery {
            status: &result.output.delivery,
            cursor: &result.output.cursor,
        },
    }
}

pub fn encode(request: &Request, result: &TaskResult) -> Result<Vec<u8>> {
    if request.delivery.format() == OutputFormat::Json {
        let records = result
            .output
            .records
            .iter()
            .map(|record| public_operation_record(request, record))
            .collect::<Result<Vec<_>>>()?;
        let mut encoded = serde_json::to_vec(&json_receipt(result, records))?;
        encoded.push(b'\n');
        return Ok(encoded);
    }
    text(request, result).map(String::into_bytes)
}

fn block(out: &mut String, path: &str, location: &str, language: &str, body: &str) {
    let _ = writeln!(out, "{}{}", scalar(path), location);
    fenced_body(out, language, body);
}

pub(super) fn fenced_body(out: &mut String, language: &str, body: &str) {
    let longest = body.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.saturating_add(1).max(3));
    let _ = writeln!(out, "{fence}{language}");
    out.push_str(body);
    // Exactly one framing LF; a real trailing newline remains in body.
    out.push('\n');
    let _ = writeln!(out, "{fence}");
}

pub(super) fn position(range: Option<&SourceRange>) -> String {
    let Some(r) = range else {
        return String::new();
    };
    match (r.begin_line, r.begin_column, r.end_line, r.end_column) {
        (Some(l), Some(c), Some(el), Some(ec)) => format!(" @{l}:{c}–{el}:{ec}"),
        (Some(l), Some(c), _, _) => format!(" @{l}:{c}"),
        _ => String::new(),
    }
}

fn external_note(kind: Option<ExternalTargetKind>, origin: Option<&ExternalOrigin>) -> String {
    let (Some(kind), Some(origin)) = (kind, origin) else {
        return String::new();
    };
    let kind = serde_json::to_value(kind).expect("external kind");
    let origin_kind = serde_json::to_value(origin.kind).expect("external origin kind");
    let identity = origin
        .identity
        .as_ref()
        .or(origin.sha256.as_ref())
        .map(|value| format!(" {}", scalar(value)))
        .unwrap_or_default();
    format!(
        " [external {} · {}{identity}]",
        atom(&kind),
        atom(&origin_kind)
    )
}

fn shared_call_path(call: &CallRelation) -> Option<&str> {
    let path = call.locations.first()?.path.as_str();
    (!path.is_empty()
        && call.sites.len() == call.locations.len()
        && call
            .sites
            .iter()
            .zip(&call.locations)
            .all(|(id, site)| &site.id == id && site.path == path))
    .then_some(path)
}

fn call_sites(
    out: &mut String,
    call: &CallRelation,
    grouped: bool,
    mut identity: impl FnMut(&str) -> String,
) {
    if grouped {
        let _ = writeln!(out, "      sites: {}", call.sites.len());
        for site in &call.locations {
            let _ = writeln!(
                out,
                "        {} {}",
                position(site.range.as_ref()).trim(),
                identity(&site.id)
            );
        }
        return;
    }
    let _ = writeln!(out, "    sites: {}", call.sites.len());
    let mut path = "";
    for id in &call.sites {
        if let Some(site) = call.locations.iter().find(|site| &site.id == id) {
            if path != site.path {
                path = &site.path;
                if !path.is_empty() {
                    let _ = writeln!(out, "      {}", scalar(path));
                }
            }
            let indent = if path.is_empty() {
                "      "
            } else {
                "        "
            };
            let _ = writeln!(
                out,
                "{indent}{} {}",
                position(site.range.as_ref()).trim(),
                identity(id)
            );
        } else {
            path = "";
            let _ = writeln!(out, "      {}", identity(id));
        }
    }
}

pub(super) fn action_text(action: QueryAction) -> &'static str {
    match action {
        QueryAction::RetryPlan => "retry this plan with a larger limit",
        QueryAction::RefineBranch => "refine this branch at the returned revision",
    }
}

pub(super) fn read_basis_text(out: &mut String, basis: &ReadBasis, indent: &str) {
    let _ = write!(out, "{indent}source: {}", basis.source_mode);
    if !basis.capture.is_empty() {
        let _ = write!(out, " capture {}", scalar(&basis.capture));
    }
    for (label, value) in [
        ("world", &basis.world),
        ("scope", &basis.scope),
        ("module", &basis.module),
    ] {
        if !(value.is_empty() || label == "scope" && value == "ALL") {
            let _ = write!(out, " {label} {}", scalar(value));
        }
    }
    out.push('\n');
}

pub(super) fn value_text(out: &mut String, value: &Value, indent: usize) {
    let pad = " ".repeat(indent);
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                if value.is_object() || value.is_array() {
                    let _ = writeln!(out, "{pad}{}", scalar(key));
                    value_text(out, value, indent + 2);
                } else {
                    let _ = writeln!(out, "{pad}{}: {}", scalar(key), atom(value));
                }
            }
        }
        Value::Array(values) => {
            for value in values {
                if value.is_object() || value.is_array() {
                    let _ = writeln!(out, "{pad}-");
                    value_text(out, value, indent + 2);
                } else {
                    let _ = writeln!(out, "{pad}- {}", atom(value));
                }
            }
        }
        _ => {
            let _ = writeln!(out, "{pad}{}", atom(value));
        }
    }
}
fn atom(value: &Value) -> String {
    match value {
        Value::String(s) => scalar(s),
        other => other.to_string(),
    }
}

fn take_fields(fields: &mut Map<String, Value>, keys: &[&str]) -> Map<String, Value> {
    keys.iter()
        .filter_map(|&key| fields.remove(key).map(|value| (key.into(), value)))
        .collect()
}

fn doctor_readiness(out: &mut String, fields: &mut Map<String, Value>) {
    out.push_str("readiness\n");
    if let Some(Value::Object(preparation)) = fields.get_mut("preparation") {
        let mut summary = take_fields(preparation, &["catalog_state", "manifest", "readiness"]);
        if summary.get("catalog_state").and_then(Value::as_str) == Some("missing") {
            summary.insert("next".into(), "codeana-cli index --prepare".into());
            // The standard preparation action is already shown above the details.
            preparation.remove("execution");
        }
        out.push_str("  preparation\n");
        value_text(out, &Value::Object(summary), 4);
    }
    if let Some(Value::Object(mut runtime)) = fields.remove("runtime") {
        let mut summary = take_fields(&mut runtime, &["state", "error"]);
        if let Some(state) = summary.remove("state") {
            summary.insert("daemon".into(), state);
        }
        summary.retain(|_, value| !value.is_null());
        value_text(out, &Value::Object(summary), 2);
    }
    if fields
        .get("effective")
        .and_then(|effective| effective.pointer("/config/languages/java/enabled"))
        .and_then(Value::as_bool)
        == Some(true)
        && fields.get("java_adapter").and_then(Value::as_str) != Some("mock-fixture-v1")
    {
        let mut java = take_fields(
            fields,
            &[
                "java_sdk_state",
                "java_sdk_error",
                "java_supported_versions",
                "java_toolchain_error",
            ],
        );
        java.retain(|_, value| !value.is_null());
        value_text(out, &Value::Object(java), 2);
    }
    for (worker, switches, error) in [
        ("python_worker", ["enabled"].as_slice(), "input_error"),
        (
            "typescript_worker",
            ["javascript_enabled", "typescript_enabled"].as_slice(),
            "sdk_error",
        ),
    ] {
        if let Some(Value::Object(details)) = fields.get_mut(worker)
            && switches
                .iter()
                .any(|&key| details.get(key).and_then(Value::as_bool) == Some(true))
        {
            let mut summary = take_fields(details, &["binary_present", "readiness", error]);
            summary.retain(|_, value| !value.is_null());
            let _ = writeln!(out, "  {worker}");
            value_text(out, &Value::Object(summary), 4);
        }
    }
    if let Some(Value::Object(capabilities)) = fields.get_mut("capabilities") {
        let textual = take_fields(capabilities, &["search_text"]);
        value_text(out, &Value::Object(textual), 2);
    }
}

pub fn record_text(request: &Request, record: Record) -> Result<Vec<u8>> {
    let result = TaskResult::success(Output {
        records: vec![record],
        evidence: Evidence::complete(),
        ..Default::default()
    });
    text_body(
        request,
        &result,
        &result.output.records,
        false,
        false,
        BTreeMap::new(),
    )
    .map(String::into_bytes)
}
fn text(request: &Request, result: &TaskResult) -> Result<String> {
    text_body(
        request,
        result,
        &result.output.records,
        true,
        false,
        BTreeMap::new(),
    )
}

pub(super) fn batch_records(
    request: &Request,
    result: &TaskResult,
    records: &[Record],
    numbered: bool,
    site_refs: BTreeMap<usize, BTreeMap<&str, String>>,
) -> Result<String> {
    text_body(request, result, records, false, numbered, site_refs)
}

fn site_signature(f: &Fact) -> &str {
    [&*f.signature, &*f.name]
        .into_iter()
        .find(|value| !value.is_empty())
        .unwrap_or(f.id.as_str())
}

fn compact_site_fields(f: &Fact) -> Result<Value> {
    let mut site = declaration_attributes(f)?;
    if let Some(fields) = site.as_object_mut() {
        if fields.get("dispatch_kind").is_some()
            && fields.get("dispatch_kind") == fields.get("dispatch")
        {
            fields.remove("dispatch_kind");
        }
        if fields.get("syntax_target").and_then(Value::as_str) == Some(site_signature(f)) {
            fields.remove("syntax_target");
        }
    }
    Ok(site)
}

fn compact_call_site(
    out: &mut String,
    row: &FactRecord,
    label: &str,
    mut site: Value,
    shared: &Map<String, Value>,
) -> Result<()> {
    let f = &row.fact;
    let signature = site_signature(f);
    let _ = writeln!(
        out,
        "  {label}call_site {}{} {}",
        scalar(signature),
        position(f.attributes.source_range.as_ref()),
        scalar(f.id.as_str())
    );
    if row.call_targets.is_empty() {
        out.push_str("    binding: unknown\n");
    }
    for binding in &row.call_targets {
        let _ = writeln!(
            out,
            "    target: {} ({}){}",
            scalar(&binding.target),
            binding.status,
            external_note(binding.target_kind, binding.target_origin.as_ref())
        );
        let mut proof = public_value(serde_json::to_value(&binding.attributes)?, false);
        if let Some(fields) = proof.as_object_mut() {
            fields.remove("source_range");
        }
        compact_attributes(&mut proof);
        if let Some(fields) = proof.as_object_mut() {
            if fields.get("dispatch_kind").is_some()
                && fields.get("dispatch_kind") == fields.get("dispatch")
            {
                fields.remove("dispatch_kind");
            }
            for key in ["dispatch", "receiver_static_type", "resolution_status"] {
                if let Some(value) = fields.get(key)
                    && site.get(key) == Some(value)
                {
                    fields.remove(key);
                }
            }
            if !binding.target.starts_with("external:") {
                for key in [
                    "external_target_fqn",
                    "external_target_language",
                    "external_target_provider_id",
                    "external_target_symbol",
                ] {
                    if fields.get(key).is_some_and(Value::is_null) {
                        fields.remove(key);
                    }
                }
            }
        }
        value_text(out, &proof, 6);
    }
    if !f.target.is_empty() {
        let _ = writeln!(out, "    target: {}", scalar(&f.target));
    }
    if !f.relation.is_empty() && !shared.contains_key("relation") {
        let _ = writeln!(out, "    relation: {}", scalar(&f.relation));
    }
    if !f.evidence_complete {
        out.push_str("    evidence: partial\n");
    }
    if let Some(depth) = row.depth {
        let _ = writeln!(out, "    depth: {depth}");
    }
    if let Some(fields) = site.as_object_mut() {
        fields.retain(|key, value| shared.get(key) != Some(value));
    }
    value_text(out, &site, 4);
    Ok(())
}

fn empty_result_text(request: &Request, result: &TaskResult) -> &'static str {
    let output = &result.output;
    let delivery = &output.delivery;
    if result.execution != ExecutionState::Completed
        || !output.records.is_empty()
        || delivery.returned != 0
        || delivery.offset != 0
    {
        return "";
    }
    let complete = result.exit_code == 0
        && delivery.state == DeliveryState::Complete
        && output.cursor.is_empty()
        && output.evidence.enumeration
        && output.evidence.semantic;
    let operation = request
        .stages
        .last()
        .filter(|_| request.operation == Operation::Pipeline)
        .map_or(request.operation, |stage| stage.operation);
    match operation {
        Operation::SearchCode | Operation::SearchComments | Operation::Resolve if complete => {
            "No matches in the current index.\n"
        }
        Operation::SearchText if complete => match output.evidence.basis.as_ref() {
            Some(basis) if basis.source_mode == SourceMode::Archive => {
                "No matches in the archived source.\n"
            }
            Some(_) => "No matches in the worktree capture.\n",
            None => "No matches.\n",
        },
        Operation::Calls
        | Operation::CallSites
        | Operation::References
        | Operation::Annotations
        | Operation::TypeRelations
        | Operation::CallableRelations
        | Operation::RuntimeImplementations
        | Operation::Dispatch
        | Operation::Trace => {
            if complete {
                "No relations in the current index.\n"
            } else {
                "No relations returned (evidence incomplete).\n"
            }
        }
        _ => "",
    }
}

fn text_body(
    request: &Request,
    result: &TaskResult,
    records: &[Record],
    footer: bool,
    numbered: bool,
    mut site_refs: BTreeMap<usize, BTreeMap<&str, String>>,
) -> Result<String> {
    let mut out = String::new();
    let graph_revision = result.revision.starts_with("rev_")
        && codeana_query::OPERATIONS.contains(&request.operation.as_str());
    let show_revision = footer && (graph_revision || result.manifest.is_some());
    if show_revision {
        let _ = writeln!(out, "revision: {}", result.revision);
    }
    if let Some(manifest) = result.manifest.as_deref() {
        let _ = writeln!(out, "manifest: {manifest}");
    }
    if footer && result.output.delivery.context.stale {
        out.push_str("stale: Workspace changes confirmed. Change scope is unknown.\n");
    }
    if footer && let Some(basis) = &result.output.evidence.basis {
        read_basis_text(&mut out, basis, "");
    }
    let mut source_group = String::new();
    let mut caller_group = None;
    let mut caller_file = None;
    let compact = request.delivery.format() == OutputFormat::CompactText;
    let batch_world = (!footer && compact).then_some(request.world.as_str());
    let group_calls =
        (footer || compact) && matches!(request.operation, Operation::Calls | Operation::Pipeline);
    let mut site_group = None;
    let mut shared_site = Map::new();
    let mut owner_group = String::new();
    let mut world_group = String::new();
    let compact_compare = request.operation == Operation::Compare && compact;
    let records = if compact_compare {
        crate::compare::text::append(records, &mut out)?;
        &[][..]
    } else {
        records
    };
    let mut records = records.iter().peekable();
    let mut numbers = numbered.then_some(1..);
    while let Some(record) = records.next() {
        let number = numbers.as_mut().and_then(Iterator::next);
        let label = number.map_or_else(String::new, |number| format!("[{number}] "));
        if !matches!(record, Record::Call(_)) {
            caller_group = None;
            caller_file = None;
        }
        if !matches!(record, Record::Fact(row) if row.fact.kind == FactKind::CallSite) {
            site_group = None;
        }
        match record {
            Record::Fact(row) => {
                let f = &row.fact;
                if compact && f.kind == FactKind::CallSite {
                    let group = (f.owner.world.as_str(), f.source.as_str(), f.parent.as_str());
                    if batch_world != Some(group.0)
                        && site_group.is_none_or(|(world, _, _)| world != group.0)
                    {
                        let _ = writeln!(out, "world: {}", scalar(group.0));
                    }
                    if site_group.is_none_or(|(world, file, _)| (world, file) != (group.0, group.1))
                    {
                        let _ = writeln!(out, "file: {}", scalar(group.1));
                    }
                    if site_group != Some(group) {
                        let _ = writeln!(out, "caller: {}", scalar(group.2));
                    }
                    let site = compact_site_fields(f)?;
                    let fields = compact::shared_site_fields(f, &site);
                    if site_group != Some(group) || shared_site != fields {
                        if !fields.is_empty() {
                            out.push_str("  site-fields:\n");
                            value_text(&mut out, &Value::Object(fields.clone()), 4);
                        } else if site_group == Some(group) && !shared_site.is_empty() {
                            out.push_str("  site-fields: {}\n");
                        }
                        shared_site = fields;
                    }
                    site_group = Some(group);
                    compact_call_site(&mut out, row, &label, site, &shared_site)?;
                    continue;
                }
                let world = f.owner.world.as_str();
                if world_group != world {
                    world_group = world.to_owned();
                    source_group.clear();
                    owner_group.clear();
                    if !world.is_empty() && batch_world != Some(world) {
                        let _ = writeln!(out, "world: {}", scalar(world));
                    }
                }
                if f.source != source_group {
                    source_group = f.source.clone();
                    owner_group.clear();
                    if !f.source.is_empty() {
                        let _ = writeln!(out, "{}", scalar(&f.source));
                    }
                }
                let signature = if !f.signature.is_empty() {
                    &f.signature
                } else if !f.name.is_empty() {
                    &f.name
                } else {
                    f.id.as_str()
                };
                let (owner, member) = signature.split_once('#').unwrap_or(("", signature));
                if !owner.is_empty() && owner != owner_group {
                    owner_group = owner.to_owned();
                    let _ = writeln!(out, "  owner {}", scalar(owner));
                }
                let indent = if owner.is_empty() { "  " } else { "    " };
                let kind = if f.attributes.element_kind().is_empty() {
                    f.kind.name().to_owned()
                } else {
                    f.attributes.element_kind().to_lowercase()
                };
                let mut attributes = if request.delivery.detail() {
                    public_value(serde_json::to_value(&f.attributes)?, true)
                } else {
                    declaration_attributes(f)?
                };
                let extras = if request.delivery.detail() {
                    String::new()
                } else {
                    primary_extras(f.kind, &mut attributes)
                };
                let _ = writeln!(
                    out,
                    "{indent}{kind} {}{}{}{}",
                    scalar(member),
                    extras,
                    position(f.attributes.source_range.as_ref()),
                    external_note(f.target_kind, f.target_origin.as_ref())
                );
                if request.operation == Operation::Resolve
                    || (signature != f.id.as_str()
                        && (matches!(f.kind, FactKind::CallSite | FactKind::Reference)
                            || !f.declaration_resolved
                            || request.delivery.detail()))
                {
                    let _ = writeln!(out, "{indent}  id: {}", scalar(f.id.as_str()));
                }
                if f.kind == FactKind::CallSite {
                    if !f.parent.is_empty() {
                        let _ = writeln!(out, "{indent}  caller: {}", scalar(&f.parent));
                    }
                    if row.call_targets.is_empty() {
                        let _ = writeln!(out, "{indent}  binding: unknown");
                    }
                    for binding in &row.call_targets {
                        let _ = writeln!(
                            out,
                            "{indent}  target: {} ({}){}",
                            scalar(&binding.target),
                            binding.status,
                            external_note(binding.target_kind, binding.target_origin.as_ref())
                        );
                        let mut proof = public_value(
                            serde_json::to_value(&binding.attributes)?,
                            request.delivery.detail(),
                        );
                        if let Value::Object(fields) = &mut proof {
                            fields.remove("source_range");
                        }
                        compact_attributes(&mut proof);
                        value_text(&mut out, &proof, indent.len() + 4);
                    }
                }
                if !f.target.is_empty() {
                    let _ = writeln!(out, "{indent}  target: {}", scalar(&f.target));
                }
                if !f.relation.is_empty() {
                    let _ = writeln!(out, "{indent}  relation: {}", scalar(&f.relation));
                }
                if !f.evidence_complete {
                    let _ = writeln!(out, "{indent}  evidence: partial");
                }
                if let Some(depth) = row.depth {
                    let _ = writeln!(out, "{indent}  depth: {depth}");
                }
                if let Some(runtime) = &row.runtime_implementation {
                    let _ = writeln!(
                        out,
                        "{indent}  instantiability: {}",
                        scalar(&runtime.instantiability)
                    );
                    let _ = writeln!(out, "{indent}  reason: {}", scalar(&runtime.reason));
                    for proof in &runtime.proof {
                        let _ = writeln!(out, "{indent}  proof: {}", scalar(proof));
                    }
                }
                for comment in &row.comment_hits {
                    let _ = writeln!(
                        out,
                        "{indent}  comment: {} @{}:{}",
                        scalar(comment.comment.id.as_str()),
                        comment.comment.range.begin_line,
                        comment.comment.range.begin_column
                    );
                }
                if let Value::Object(fields) = &mut attributes {
                    for key in ["source_range", "element_kind", "entity_kind", "metadata"] {
                        fields.remove(key);
                    }
                    if request.operation == Operation::Resolve
                        && fields.get("id").and_then(Value::as_str) == Some(f.id.as_str())
                    {
                        fields.remove("id");
                    }
                }
                if !request.delivery.detail() {
                    compact_attributes(&mut attributes);
                }
                value_text(&mut out, &attributes, indent.len() + 2);
            }
            Record::Source(s) => {
                let mut body = s.text.clone();
                let mut end = s.span.end;
                let mut range = s.range.clone();
                while let Some(Record::Source(next)) = records.peek() {
                    if next.path != s.path
                        || next.hash != s.hash
                        || next.span.start != end
                        || next.language != s.language
                    {
                        break;
                    }
                    body.push_str(&next.text);
                    end = next.span.end;
                    if let (Some(range), Some(next_range)) = (&mut range, &next.range) {
                        range.end_line = next_range.end_line;
                        range.end_column = next_range.end_column;
                    }
                    records.next();
                }
                block(
                    &mut out,
                    &s.path,
                    &position(range.as_ref()),
                    &s.language,
                    &body,
                );
            }
            Record::Call(call) => {
                if caller_group != Some(call.from.as_str()) {
                    caller_group = Some(call.from.as_str());
                    caller_file = None;
                    let _ = writeln!(out, "{}", scalar(&call.from));
                }
                let path = group_calls.then(|| shared_call_path(call)).flatten();
                if let Some(file) = path
                    && caller_file != path
                {
                    let _ = writeln!(out, "  file: {}", scalar(file));
                }
                caller_file = path;
                let indent = if path.is_some() { "    " } else { "  " };
                let _ = writeln!(
                    out,
                    "{indent}{label}{} {}{}",
                    scalar(&call.kind),
                    scalar(&call.to),
                    external_note(call.target_kind, call.target_origin.as_ref())
                );
                if call.recursion.is_some() {
                    let _ = writeln!(out, "{indent}  recursion: direct");
                }
                let mut references = number.and_then(|number| site_refs.remove(&number));
                call_sites(&mut out, call, path.is_some(), |id| {
                    references
                        .as_mut()
                        .and_then(|refs| refs.remove(id))
                        .unwrap_or_else(|| scalar(id))
                });
            }
            Record::Trace(path) => compact::trace(&mut out, path),
            Record::Dispatch(candidate) => {
                let mut group = vec![candidate];
                while let Some(Record::Dispatch(next)) = records.peek() {
                    if !compact::same_dispatch(candidate, next) {
                        break;
                    }
                    group.push(next);
                    records.next();
                }
                compact::dispatch(&mut out, &group)?;
            }
            Record::Text(row) => {
                let mut lines = std::collections::BTreeMap::new();
                let mut hits = vec![row.line];
                let add = |lines: &mut std::collections::BTreeMap<usize, String>,
                           row: &TextMatch| {
                    for line in row
                        .context_before
                        .iter()
                        .chain(row.context_after.iter())
                        .flatten()
                    {
                        lines.insert(line.line, line.text.clone());
                    }
                    lines.insert(row.line, row.text.clone());
                };
                add(&mut lines, row);
                while let Some(Record::Text(next)) = records.peek() {
                    let begin = next
                        .context_before
                        .as_ref()
                        .and_then(|c| c.first())
                        .map_or(next.line, |l| l.line);
                    if next.path != row.path
                        || next.hash != row.hash
                        || begin > lines.last_key_value().map_or(0, |(l, _)| *l) + 1
                    {
                        break;
                    }
                    hits.push(next.line);
                    add(&mut lines, next);
                    records.next();
                }
                let begin = *lines.first_key_value().expect("match line").0;
                let end = *lines.last_key_value().expect("match line").0;
                let body = lines
                    .values()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join("\n");
                block(
                    &mut out,
                    &row.path,
                    &format!(" @{begin}–{end} matches:{}", compact::hit_ranges(&hits)),
                    "",
                    &body,
                );
            }
            Record::Comment(row) => {
                let c = &row.comment;
                block(
                    &mut out,
                    &c.source_file,
                    &format!(
                        " @{}:{}–{}:{}",
                        c.range.begin_line,
                        c.range.begin_column,
                        c.range.end_line,
                        c.range.end_column
                    ),
                    "",
                    &c.body,
                );
                for link in &row.links {
                    if let Some(id) = &link.declaration {
                        let _ =
                            writeln!(out, "  {}: {}", link.relation.as_str(), scalar(id.as_str()));
                    }
                }
                for hit in &row.hits {
                    let _ = writeln!(
                        out,
                        "  hit: {}:{}–{}:{}",
                        hit.source.begin_line,
                        hit.source.begin_column,
                        hit.source.end_line,
                        hit.source.end_column
                    );
                }
            }
            Record::Project(project) => {
                let _ = writeln!(out, "sources: {}", project.sources);
                for (kind, count) in &project.counts {
                    let _ = writeln!(out, "{kind}: {count}");
                }
            }
            Record::Group(group) => {
                if let Some(package) = &group.package
                    && group.module.is_none()
                    && group.target_package.is_none()
                    && group.relation.is_none()
                    && group.extra.is_empty()
                    && !request.delivery.detail()
                {
                    let _ = writeln!(
                        out,
                        "package {} declarations {}",
                        scalar(package),
                        group.count
                    );
                } else {
                    value_text(
                        &mut out,
                        &public_record(record, request.delivery.detail())?,
                        0,
                    );
                }
            }
            Record::Display(_) | Record::Compare(_) => {
                let mut value = public_operation_record(request, record)?;
                if request.operation == Operation::Index
                    && !request.delivery.detail()
                    && let Value::Object(fields) = &mut value
                {
                    for key in [
                        "revision",
                        "mode",
                        "facts",
                        "statistics",
                        "ack_warning",
                        "manifest",
                        "profile",
                        "producer",
                    ] {
                        fields.remove(key);
                    }
                }
                if !request.delivery.detail()
                    && let Value::Object(fields) = &mut value
                {
                    match request.operation {
                        Operation::Doctor => {
                            doctor_readiness(&mut out, fields);
                            for key in ["effective", "inspected_executable", "java_bundle"] {
                                fields.remove(key);
                            }
                        }
                        Operation::Report => {
                            for key in ["effective", "context", "schema_version", "level"] {
                                fields.remove(key);
                            }
                            if let Some(Value::Object(global)) = fields.get_mut("global") {
                                global.remove("next_steps");
                            }
                            if let Some(Value::Object(result)) = fields.get_mut("result") {
                                result.remove("output");
                                result.remove("revision");
                                result.remove("producer");
                            }
                        }
                        _ => {}
                    }
                }
                value_text(&mut out, &value, 0);
            }
        }
    }
    if !footer {
        return Ok(out);
    }
    out.push_str(empty_result_text(request, result));
    if matches!(request.operation, Operation::Index)
        || result.publication == PublicationState::Published
    {
        let _ = writeln!(out, "index: {}", result.publication);
    }
    if matches!(result.gate, GateState::Rejected | GateState::Unknown) {
        let _ = writeln!(out, "gate: {}", result.gate);
    }
    let evidence = &result.output.evidence;
    if !evidence.semantic {
        let _ = writeln!(
            out,
            "semantic: {}",
            if result.assessment == Assessment::Unknown {
                "unknown"
            } else {
                "partial"
            }
        );
        for reason in &evidence.reasons {
            let _ = writeln!(out, "  {}", scalar(reason));
        }
    } else if !evidence.reasons.is_empty() {
        for reason in &evidence.reasons {
            let _ = writeln!(out, "reason: {}", scalar(reason));
        }
    }
    let limits: Vec<_> = evidence
        .limits
        .iter()
        .filter(|s| {
            !matches!(
                s.as_str(),
                "page" | "output_bytes" | "terminal_evidence_details"
            )
        })
        .collect();
    if !evidence.enumeration
        && (evidence.limits.is_empty() || !limits.is_empty())
        && (evidence.stages.is_empty()
            || limits.iter().any(|limit| {
                !evidence
                    .stages
                    .iter()
                    .any(|issue| issue.limits.contains(limit))
            }))
    {
        out.push_str(if evidence.limits.is_empty() {
            "computation: unknown\n"
        } else {
            "computation: limited\n"
        });
        for limit in limits {
            let _ = writeln!(out, "  {}", scalar(limit));
        }
    }
    for issue in &evidence.stages {
        let state = if issue.skipped {
            "skipped"
        } else if !issue.enumeration {
            "limited"
        } else {
            "partial"
        };
        let _ = write!(out, "stage {} {}: {state}", issue.stage, issue.operation);
        for reason in issue.limits.iter().chain(&issue.reasons) {
            let _ = write!(out, " {}", scalar(reason));
        }
        if let Some(action) = issue.next {
            let _ = write!(out, " ({})", action_text(action));
        }
        out.push('\n');
    }
    let d = &result.output.delivery;
    if !result.output.cursor.is_empty() {
        if d.range_known && !matches!(d.state, DeliveryState::Partial | DeliveryState::Failed) {
            let _ = write!(out, "results: {}–{}", d.offset + 1, d.offset + d.returned);
            if let Some(total) = d.total {
                let _ = write!(out, " / {total}");
            }
            out.push('\n');
        }
        out.push_str("delivery: page\n");
        let _ = writeln!(out, "cursor: {}", scalar(&result.output.cursor));
    }
    if matches!(d.state, DeliveryState::Partial | DeliveryState::Failed) {
        let _ = writeln!(
            out,
            "delivery: {}",
            if d.state == DeliveryState::Partial {
                "partial"
            } else {
                "failed"
            }
        );
    }
    if matches!(result.report.as_str(), "pending" | "failed" | "unknown") {
        let _ = writeln!(out, "report: {}", result.report);
    }
    if result.exit_code != 0 {
        if result.execution == ExecutionState::Completed {
            out.push_str("execution: completed\n");
        }
        if result.code != ErrorCode::QualityGateRejected {
            let _ = writeln!(out, "error: {}: {}", result.code, scalar(&result.message));
        }
        if let Some(change) = &result.revision_change {
            let _ = writeln!(out, "expected-revision: {}", scalar(&change.expected));
            let _ = writeln!(out, "current-revision: {}", scalar(&change.current));
        }
    }
    if !compact_compare && (request.delivery.detail() || !request.revision.is_empty()) {
        if !show_revision && !result.revision.is_empty() {
            let _ = writeln!(out, "revision: {}", result.revision);
        }
        if !result.producer.is_empty() {
            let _ = writeln!(out, "producer: {}", scalar(&result.producer));
        }
    }
    out.push_str("end\n");
    Ok(out)
}

/// Stage in the destination directory, then atomically publish without clobbering.
pub fn export_file(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write as _;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path).map_err(|e| {
        DomainError::new(
            ErrorCode::ExportPathExistsOrUnavailable,
            e.error.to_string(),
        )
    })?;
    std::fs::File::open(parent)?.sync_all()?;
    Ok(())
}

pub fn export_receipt(
    request: &Request,
    result: &TaskResult,
    path: &std::path::Path,
) -> Result<Vec<u8>> {
    let mut receipt = result.clone();
    receipt.output.records.clear();
    if request.delivery.format() == OutputFormat::Json {
        let mut value: Value = serde_json::from_slice(&encode(request, &receipt)?)?;
        value.as_object_mut().expect("receipt object").insert(
            "exported".into(),
            Value::String(path.to_string_lossy().into_owned()),
        );
        let mut bytes = serde_json::to_vec(&value)?;
        bytes.push(b'\n');
        Ok(bytes)
    } else {
        let mut bytes = format!("exported: {}\n", scalar(&path.to_string_lossy())).into_bytes();
        bytes.extend(encode(request, &receipt)?);
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graph_text_expands_within_each_path_and_world() -> Result<()> {
        let first = DispatchCandidate {
            call_site: "call-site:fixture".into(),
            world: "world-a".into(),
            algorithm: Some("CHA".into()),
            analysis_world: Some("workspace-closed".into()),
            binding_origin: Some("modeled".into()),
            candidate: Some("possible".into()),
            executable: Some(false),
            modeled: Some(ModeledBinding {
                basis: Some("receiver".into()),
                ..Default::default()
            }),
            binding: Some(FactStatus::Resolved),
            possible: true,
            target: Some("symbol-a".into()),
            proof: vec!["call-target:fixture".into()],
            type_proof: Some(vec!["edge:receiver".into()]),
        };
        let second = DispatchCandidate {
            candidate: Some("resolved".into()),
            executable: Some(true),
            possible: false,
            target: Some("symbol-b".into()),
            ..first.clone()
        };
        let third = DispatchCandidate {
            world: "world-b".into(),
            ..second.clone()
        };
        let recursive = CallRelation {
            from: "@1".into(),
            to: "@1".into(),
            sites: vec!["call-site:recursive".into(), "call-site:recursive".into()],
            locations: vec![],
            kind: "resolved_call".into(),
            recursion: Some(Recursion::Direct),
            target_kind: None,
            target_origin: None,
            depth: Some(1),
        };
        let path = TracePath {
            from: "@1".into(),
            to: "leaf".into(),
            nodes: ["@1", "@1", "leaf"].map(str::to_owned).to_vec(),
            hops: vec![recursive],
        };
        let result = TaskResult::success(Output {
            records: vec![
                Record::Dispatch(first),
                Record::Dispatch(second),
                Record::Dispatch(third),
                Record::Trace(path),
            ],
            evidence: Evidence::complete(),
            ..Default::default()
        });
        let rendered = text(&Request::default(), &result)?;
        let (a, b) = rendered
            .split_once("  world: world-b\n")
            .expect("second world");
        assert_eq!(rendered.matches("call: call-site:fixture").count(), 2);
        assert_eq!(a.matches("proof: @p1").count(), 2);
        assert_eq!(a.matches("type-proof: @p2").count(), 2);
        assert!(a.contains("binding-origin: modeled\n    executable: false"));
        assert!(a.contains("basis: receiver"));
        assert!(a.contains("binding: resolved\n    possible: symbol-a"));
        assert!(b.contains("target: symbol-b\n    proof: call-target:fixture"));
        assert!(!b.contains("@p"));
        assert!(b.contains("\"@1\" → @3"));
        assert!(b.contains("resolved_call \"@1\" → \"@1\""));
        assert_eq!(b.matches("call-site:recursive").count(), 2);
        Ok(())
    }

    #[test]
    fn site_groups_reset_missing_fields_and_text_intervals_keep_gaps() -> Result<()> {
        let call_site = |id: &str, attributes: Value| -> Result<Record> {
            let fact = serde_json::from_value(serde_json::json!({
                "id": id,
                "kind": "call_site",
                "owner": {"id":"A.java", "kind":"file", "producer":"java", "world":"world"},
                "source": "A.java",
                "parent": "caller",
                "attributes": attributes,
                "evidence_complete": true,
            }))?;
            Ok(Record::Fact(Box::new(FactRecord {
                fact,
                call_targets: Vec::new(),
                comment_hits: Vec::new(),
                depth: None,
                runtime_implementation: None,
            })))
        };
        let mut request = Request {
            operation: Operation::CallSites,
            delivery: DeliveryOptions {
                format: Some(OutputFormat::CompactText),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut result = TaskResult::success(Output {
            records: vec![
                call_site(
                    "call-site:explicit-null",
                    serde_json::json!({"context": null}),
                )?,
                call_site("call-site:missing", serde_json::json!({}))?,
            ],
            evidence: Evidence::complete(),
            ..Default::default()
        });
        let rendered = text(&request, &result)?;
        assert!(rendered.contains("site-fields:\n    context: null\n"));
        assert!(rendered.contains("site-fields: {}\n  call_site call-site:missing"));
        assert_eq!(rendered.matches("binding: unknown").count(), 2);

        request.operation = Operation::SearchText;
        request.delivery = DeliveryOptions::default();
        result.output.records = [1, 2, 4]
            .into_iter()
            .map(|line| {
                Record::Text(TextMatch {
                    path: "file.txt".into(),
                    line,
                    text: format!("matched {line}"),
                    hash: "hash".into(),
                    context_before: (line == 4).then(|| {
                        vec![TextLine {
                            line: 3,
                            text: "context".into(),
                        }]
                    }),
                    context_after: None,
                })
            })
            .collect();
        let rendered = text(&request, &result)?;
        assert!(rendered.contains("matches:1-2,4"));
        assert!(rendered.contains("matched 1\nmatched 2\ncontext\nmatched 4\n"));
        Ok(())
    }

    #[test]
    fn external_text_uses_the_coordinate_then_the_original_digest() {
        let mut origin = ExternalOrigin {
            kind: ExternalOriginKind::Jar,
            identity: Some("fixture:dep:1".into()),
            sha256: Some("digest".into()),
        };
        assert_eq!(
            external_note(Some(ExternalTargetKind::Method), Some(&origin)),
            " [external method · jar fixture:dep:1]"
        );
        origin.identity = None;
        assert_eq!(
            external_note(Some(ExternalTargetKind::Field), Some(&origin)),
            " [external field · jar digest]"
        );
    }

    #[test]
    fn call_groups_keep_site_order_and_restart_at_a_new_file_caller_or_page() {
        fn call(from: &str, to: &str, sites: &[(&str, &str)]) -> Record {
            Record::Call(CallRelation {
                from: from.into(),
                to: to.into(),
                kind: "resolved_call".into(),
                target_kind: None,
                target_origin: None,
                depth: Some(1),
                recursion: CallRelation::recursion_for(from, to),
                sites: sites.iter().map(|(id, _)| (*id).into()).collect(),
                locations: sites
                    .iter()
                    .filter(|(_, path)| *path != "missing")
                    .map(|(id, path)| CallSiteLocation {
                        id: (*id).into(),
                        path: (*path).into(),
                        range: Some(SourceRange {
                            begin_line: Some(2),
                            begin_column: Some(3),
                            end_line: Some(2),
                            end_column: Some(6),
                        }),
                    })
                    .collect(),
            })
        }
        let records = vec![
            call("a", "a", &[("self", "A.java"), ("second", "A.java")]),
            call("a", "b", &[("third", "A.java")]),
            call("a", "c", &[("different", "B.java")]),
            call("z", "c", &[("other-caller", "B.java")]),
            call(
                "z",
                "d",
                &[
                    ("identified", "B.java"),
                    ("unknown", "missing"),
                    ("after-unknown", "B.java"),
                    ("mixed", "A.java"),
                    ("no-file", ""),
                ],
            ),
            call("z", "e", &[("after-mixed", "B.java")]),
        ];
        let mut result = TaskResult::success(Output {
            records: records.clone(),
            evidence: Evidence::complete(),
            revision: "rev_test".into(),
            ..Default::default()
        });
        let mut request = Request {
            operation: Operation::Calls,
            ..Default::default()
        };
        let rendered = text(&request, &result).unwrap();
        assert!(
            rendered.starts_with(concat!(
                "revision: rev_test\na\n  file: A.java\n",
                "    resolved_call a\n      recursion: direct\n      sites: 2\n",
                "        @2:3–2:6 self\n        @2:3–2:6 second\n",
                "    resolved_call b\n      sites: 1\n        @2:3–2:6 third\n",
                "  file: B.java\n",
            )),
            "{rendered}"
        );
        assert!(
            rendered.contains(concat!(
                "z\n  file: B.java\n    resolved_call c\n      sites: 1\n",
                "        @2:3–2:6 other-caller\n",
                "  resolved_call d\n    sites: 5\n      B.java\n        @2:3–2:6 identified\n",
                "      unknown\n      B.java\n        @2:3–2:6 after-unknown\n",
                "      A.java\n        @2:3–2:6 mixed\n      @2:3–2:6 no-file\n",
                "  file: B.java\n    resolved_call e\n",
            )),
            "{rendered}"
        );
        assert!(rendered.ends_with("end\n"));
        request.delivery.format = Some(OutputFormat::Json);
        let json: Value = serde_json::from_slice(&encode(&request, &result).unwrap()).unwrap();
        assert_eq!(
            json["records"],
            Value::Array(records.iter().map(|r| r.wire().unwrap()).collect())
        );

        request.delivery.format = None;
        request.operation = Operation::Pipeline;
        assert_eq!(text(&request, &result).unwrap(), rendered);
        result.output.records = vec![records[1].clone()];
        assert!(
            text(&request, &result)
                .unwrap()
                .starts_with("revision: rev_test\na\n  file: A.java\n    resolved_call b\n")
        );
    }

    #[test]
    fn doctor_text_prioritizes_observed_readiness_and_keeps_the_detail_projection() {
        let mut report = serde_json::json!({
            "runtime": {"generation": "generation-1", "state": "running", "pid": 42},
            "inspected_executable": "/fixture/bin/codeana-cli",
            "effective": {"config": {"languages": {"java": {"enabled": true}}}},
            "preparation": {
                "manifest": ".code-ana/inputs.json",
                "catalog_state": "missing",
                "readiness": "requires_index_validation",
                "execution": "index --prepare; external metadata only; no target compilation"
            },
            "java_adapter": "unavailable",
            "java_sdk_state": "invalid",
            "java_sdk_error": "SDK_PLATFORM_MISMATCH",
            "java_toolchain_error": "JDK_REQUIRED",
            "python_worker": {
                "enabled": true, "binary_present": false, "input_error": "PYTHON_INPUTS_REQUIRED",
                "readiness": "requires_index_validation"
            },
            "typescript_worker": {
                "typescript_enabled": false, "javascript_enabled": true, "binary_present": true,
                "sdk_error": "TYPESCRIPT_SDK_REQUIRED", "readiness": "requires_index_validation"
            },
            "capabilities": {"search_text": "available"}
        });
        let mut request = Request {
            operation: Operation::Doctor,
            ..Default::default()
        };
        let mut result = TaskResult::success(Output {
            records: vec![Record::display(&report).unwrap()],
            evidence: Evidence::complete(),
            ..Default::default()
        });
        let brief = text(&request, &result).unwrap();
        assert!(brief.starts_with("readiness\n  preparation\n    catalog_state: missing\n"));
        let summary = brief.split("\ncapabilities\n").next().unwrap();
        for detail in [
            "next: \"codeana-cli index --prepare\"",
            "daemon: running",
            "java_sdk_state: invalid",
            "java_sdk_error: SDK_PLATFORM_MISMATCH",
            "java_toolchain_error: JDK_REQUIRED",
            "input_error: PYTHON_INPUTS_REQUIRED",
            "sdk_error: TYPESCRIPT_SDK_REQUIRED",
            "search_text: available",
        ] {
            assert!(summary.contains(detail), "{brief}");
        }
        assert_eq!(brief.matches("index --prepare").count(), 1);
        assert!(!brief.contains("generation-1"));
        assert!(!brief.contains("inspected_executable"));

        request.delivery.detail = Some(true);
        let detail = text(&request, &result).unwrap();
        assert!(!detail.starts_with("readiness\n"));
        assert!(detail.contains("generation-1"));
        assert!(detail.contains("inspected_executable: /fixture/bin/codeana-cli"));
        assert!(detail.contains("external metadata only"));
        request.delivery.format = Some(OutputFormat::Json);
        let json: Value = serde_json::from_slice(&encode(&request, &result).unwrap()).unwrap();
        assert_eq!(json["records"][0], report);

        request.delivery = DeliveryOptions::default();
        report["preparation"]["catalog_state"] = "present_unverified".into();
        report["java_sdk_state"] = "present_unverified".into();
        report["java_sdk_error"] = Value::Null;
        report["java_toolchain_error"] = Value::Null;
        result.output.records = vec![Record::display(&report).unwrap()];
        let present = text(&request, &result).unwrap();
        assert!(present.contains("catalog_state: present_unverified"));
        assert!(present.contains("java_sdk_state: present_unverified"));
        assert!(!present.contains("next:"));
    }

    #[test]
    fn raw_data_cannot_fake_a_receipt_and_keeps_its_last_newline() {
        for body in ["end", "end\n", "```\r\n中😀\n", ""] {
            let mut encoded = String::new();
            block(&mut encoded, "end", " @1:1", "", body);
            let mut lines = encoded.splitn(3, '\n');
            lines.next();
            let fence = lines.next().unwrap();
            let rest = lines.next().unwrap();
            let suffix = format!("\n{fence}\n");
            assert_eq!(rest.strip_suffix(&suffix).unwrap(), body);
        }
    }

    #[test]
    fn compact_sites_keep_unknown_bindings_and_differing_worlds_and_proof() {
        let site = |world: &str, id: &str| {
            serde_json::from_value::<Fact>(serde_json::json!({
                "id": id, "kind": "call_site", "source": "A.java", "parent": "caller",
                "name": "service.run", "owner": {"world": world, "producer": "p", "kind": "source", "id": "A.java"},
                "attributes": {
                    "dispatch": "INSTANCE", "dispatch_kind": "INSTANCE", "syntax_target": "service.run",
                    "receiver_static_type": "Base", "resolution_status": "exact",
                    "vendor": {"dispatch": "different evidence", "unknown": null, "value": false}
                }
            }))
            .unwrap()
        };
        let binding = serde_json::from_value::<Fact>(serde_json::json!({
            "id": "target", "kind": "call_target", "target": "Declared#run()", "status": "resolved",
            "owner": {"world": "w1", "producer": "p", "kind": "source", "id": "A.java"},
            "attributes": {"dispatch": "INSTANCE", "dispatch_kind": "INTERFACE",
                           "receiver_static_type": "Concrete", "resolution_status": "exact"}
        }))
        .unwrap();
        let mut first = Record::from(site("w1", "site1"));
        if let Record::Fact(row) = &mut first {
            row.call_targets.push(binding);
        }
        let request = Request {
            operation: Operation::CallSites,
            delivery: DeliveryOptions {
                format: Some(OutputFormat::CompactText),
                ..Default::default()
            },
            ..Default::default()
        };
        let result = TaskResult::success(Output {
            records: vec![first, Record::from(site("w2", "site2"))],
            evidence: Evidence::complete(),
            ..Default::default()
        });
        let body = text(&request, &result).unwrap();
        for expected in [
            "world: w1",
            "world: w2",
            "target: Declared#run() (resolved)",
            "binding: unknown",
            "dispatch_kind: INTERFACE",
            "receiver_static_type: Concrete",
            "receiver_static_type: Base",
            "dispatch: \"different evidence\"",
            "unknown: null",
            "value: false",
        ] {
            assert!(body.contains(expected), "{body}");
        }
        assert_eq!(body.matches("caller: caller").count(), 2);
        assert_eq!(body.matches("resolution_status: exact").count(), 2);
        assert!(!body.contains("syntax_target:"));
    }

    #[test]
    fn declaration_projection_keeps_one_signature_and_preserves_richer_types_and_extensions() {
        let fact: Fact = serde_json::from_value(serde_json::json!({
            "id":"method-id","kind":"declaration","owner":{"world":"w","producer":"p","kind":"source","id":"A.java"},
            "source":"A.java","name":"greet","signature":"p.A#greet(java.lang.String)","evidence_complete":true,"declaration_resolved":true,
            "attributes":{"language":"java","element_kind":"METHOD","modifiers":["public"],"declared_modifiers":["public"],"implicit_modifiers":[],"signature":"greet(java.lang.String name)","parameters":[{"name":"name","type":"java.lang.String"}],"returnType":"java.lang.String","visibility":"public","business_pk":42,"display_custom":"meaningful","vendor":{"hash":"proof","enabled":false,"unknown":null,"empty":"","display_name":"business label","business_pk":42}}
        })).unwrap();
        let body =
            String::from_utf8(record_text(&Request::default(), fact.clone().into()).unwrap())
                .unwrap();
        assert!(body.contains("method greet(java.lang.String) -> java.lang.String [public]"));
        assert!(body.contains("parameter-names: name"));
        assert!(!body.contains("signature:"));
        assert!(!body.contains("declared_modifiers"));
        assert!(body.contains("enabled: false"));
        assert!(body.contains("unknown: null"));
        assert!(body.contains("hash: proof"));
        assert!(body.contains("display_name: \"business label\""));
        assert!(body.contains("business_pk: 42"));
        assert!(body.contains("display_custom: meaningful"));
        assert!(body.contains("empty: \"\""));
        let projected = public_record(&Record::from(fact.clone()), false).unwrap();
        assert!(projected.get("name").is_none());
        assert!(projected["attributes"].get("signature").is_none());
        assert_eq!(projected["attributes"]["vendor"]["unknown"], Value::Null);
        let mut generic = fact;
        generic.signature = "p.A#greet(java.lang.Object)".into();
        let body =
            String::from_utf8(record_text(&Request::default(), generic.into()).unwrap()).unwrap();
        assert!(body.contains("type: java.lang.String"));
    }
    #[test]
    fn exceptional_dimensions_remain_independent() {
        let mut r = TaskResult::success(Output {
            evidence: Evidence::complete(),
            ..Default::default()
        });
        r.output.evidence.semantic = false;
        r.output.evidence.reasons.push("missing_inputs".into());
        r.output.cursor = "page:2".into();
        let text = String::from_utf8(encode(&Request::default(), &r).unwrap()).unwrap();
        assert!(text.contains("semantic: partial"));
        assert!(text.contains("delivery: page"));
        assert!(!text.contains("computation: limited"));
        assert!(text.ends_with("end\n"));
        let request = Request {
            operation: Operation::SearchCode,
            ..Default::default()
        };
        let mut limited = TaskResult::success(Output {
            evidence: Evidence::complete(),
            ..Default::default()
        });
        limited.output.evidence.enumeration = false;
        let text = String::from_utf8(encode(&request, &limited).unwrap()).unwrap();
        assert!(!text.contains("No matches"));
    }
}

#[cfg(test)]
mod export_tests {
    use super::*;
    #[test]
    fn two_exporters_never_clobber_each_other() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("answer.txt");
        let handles: Vec<_> = [b"first".to_vec(), b"second".to_vec()]
            .into_iter()
            .map(|body| {
                let path = path.clone();
                std::thread::spawn(move || export_file(&path, &body).is_ok())
            })
            .collect();
        assert_eq!(
            handles
                .into_iter()
                .map(|h| h.join().unwrap())
                .filter(|won| *won)
                .count(),
            1
        );
        let body = std::fs::read(path).unwrap();
        assert!(body == b"first" || body == b"second");
    }
}
