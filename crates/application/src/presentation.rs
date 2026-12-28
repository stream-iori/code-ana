//! Agent-facing projection and codecs. Business facts are read from typed records;
//! JSON values below are confined to the presentation boundary and operation display DTOs.
use anyhow::Result;
use codeana_model::{
    Assessment, CallRelation, CommentMatch, DeliveryState, DispatchCandidate, DomainError,
    ErrorCode, Evidence, ExecutionState, ExternalOrigin, ExternalTargetKind, Fact, FactAttributes,
    FactKind, FactRecord, GateState, Operation, Output, OutputFormat, PUBLIC_PROJECTION_VERSION,
    PublicationState, QueryAction, ReadBasis, Record, ReportState, RevisionChange, SourceMode,
    SourceRange, SourceSnippet, TaskInput, TaskResult, TextMatch, TracePath,
};
use serde::Serialize;
use serde_json::{Map, Value};
use std::{collections::BTreeMap, fmt::Write};

mod compact;
mod projection;
pub(crate) mod recovery;
mod text;
use text::text_body;

pub(crate) fn reference(id: &str, width: u8) -> String {
    use sha2::{Digest, Sha256};
    if !(8..=64).contains(&width) || id.is_empty() {
        return scalar(id);
    }
    let hash = format!("{:x}", Sha256::digest(id.as_bytes()));
    format!("@{}", &hash[..usize::from(width)])
}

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
    if let Record::Fact(row) = record
        && !detail
    {
        match row.fact.kind {
            FactKind::Declaration
                if row.runtime_implementation.is_none() && row.comment_hits.is_empty() =>
            {
                return projection::summary(row);
            }
            FactKind::CallSite => return Ok(projection::site(row)),
            _ => {}
        }
    }
    let mut value = public_value(record.wire()?, detail);
    if let Value::Object(fields) = &mut value {
        if let Record::Fact(row) = record {
            fields.remove("metadata");
            fields.insert(
                "attributes".into(),
                public_value(serde_json::to_value(&row.fact.attributes)?, detail),
            );
            if detail {
                projection::detail(fields, &row.fact);
            }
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

pub fn public_operation_record(request: &TaskInput, record: &Record) -> Result<Value> {
    if request.delivery.view == codeana_model::QueryView::Debug
        && let Record::Fact(row) = record
    {
        let mut value = public_record(record, true)?;
        value["diagnostics"] = public_value(serde_json::to_value(&row.fact.attributes)?, true);
        return Ok(value);
    }
    let mut value = public_record(record, request.delivery.detail())?;
    if request.command.operation == Operation::Report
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
struct Status<'a> {
    execution: ExecutionState,
    assessment: Assessment,
    gate: GateState,
    publication: PublicationState,
    report: &'a ReportState,
    exit_code: i32,
}

#[derive(Serialize)]
struct ResponseContext<'a> {
    revision: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    manifest: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision_change: Option<&'a RevisionChange>,
    producer: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    world: Option<&'a str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    stale: bool,
}

#[derive(Serialize)]
struct Failure<'a> {
    code: &'a ErrorCode,
    message: &'a str,
}

#[derive(Serialize)]
pub(super) struct JsonReceipt<'a, D> {
    version: u32,
    operation: &'a str,
    status: Status<'a>,
    context: ResponseContext<'a>,
    data: D,
    evidence: &'a Evidence,
    delivery: JsonDelivery<'a>,
    error: Option<Failure<'a>>,
}

#[derive(Serialize)]
pub(super) struct Records<R> {
    records: R,
}

#[derive(Serialize)]
struct JsonDelivery<'a> {
    state: DeliveryState,
    returned: usize,
    offset: usize,
    range_known: bool,
    total: Option<usize>,
    strict_rejected: bool,
    cursor: &'a str,
}

impl<'a, D> JsonReceipt<'a, D> {
    pub(super) fn new(operation: &'a str, result: &'a TaskResult, data: D) -> Self {
        Self {
            version: PUBLIC_PROJECTION_VERSION,
            operation,
            data,
            status: Status {
                execution: result.execution,
                assessment: result.assessment,
                gate: result.gate,
                publication: result.publication,
                report: &result.report,
                exit_code: result.exit_code,
            },
            context: ResponseContext {
                revision: &result.revision,
                manifest: result.manifest.as_deref(),
                revision_change: result.revision_change.as_ref(),
                producer: &result.producer,
                request_id: None,
                world: None,
                stale: result.output.delivery.context.stale,
            },
            error: (result.code != ErrorCode::Ok).then_some(Failure {
                code: &result.code,
                message: &result.message,
            }),
            evidence: &result.output.evidence,
            delivery: JsonDelivery {
                state: result.output.delivery.state,
                returned: result.output.delivery.returned,
                offset: result.output.delivery.offset,
                range_known: result.output.delivery.range_known,
                total: result.output.delivery.total,
                strict_rejected: result.output.delivery.strict_rejected,

                cursor: &result.output.cursor,
            },
        }
    }

    pub(super) fn batch_context(mut self, request_id: &'a str, world: &'a str) -> Self {
        self.context.request_id = Some(request_id);
        self.context.world = Some(world);
        self
    }
}

pub(super) fn json_receipt<R>(
    operation: Operation,
    result: &TaskResult,
    records: R,
) -> JsonReceipt<'_, Records<R>> {
    let name = match operation {
        Operation::Unspecified => "local",
        _ => operation.as_str(),
    };
    JsonReceipt::new(name, result, Records { records })
}

pub fn encode(request: &TaskInput, result: &TaskResult) -> Result<Vec<u8>> {
    encode_named(request, result, request.command.operation.as_str())
}

pub(crate) fn encode_named(
    request: &TaskInput,
    result: &TaskResult,
    operation: &str,
) -> Result<Vec<u8>> {
    if request.delivery.format() == OutputFormat::Json {
        let records = result
            .output
            .records
            .iter()
            .map(|record| public_operation_record(request, record))
            .collect::<Result<Vec<_>>>()?;
        let mut encoded =
            serde_json::to_vec(&JsonReceipt::new(operation, result, Records { records }))?;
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
            summary.insert("next".into(), "codeana-cli index build --prepare".into());
            // The standard preparation action is already shown above the details.
            preparation.remove("execution");
        }
        out.push_str("  preparation\n");
        value_text(out, &Value::Object(summary), 4);
    }
    if let Some(Value::Object(mut runtime)) = fields.remove("runtime") {
        let mut summary = take_fields(&mut runtime, &["state", "error", "graph_issues"]);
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
        ("go_worker", ["enabled"].as_slice(), "sdk_error"),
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

pub fn record_text(request: &TaskInput, record: Record) -> Result<Vec<u8>> {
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
fn text(request: &TaskInput, result: &TaskResult) -> Result<String> {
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
    request: &TaskInput,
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
        fields.remove("site_range");
        for key in ["dispatch_kind", "receiver_static_type"] {
            if fields.get(key).is_some_and(Value::is_null) {
                fields.remove(key);
            }
        }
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
    let signature = if row.reference_width != 0 && signature == f.id.as_str() {
        "<unknown>"
    } else {
        signature
    };
    let _ = writeln!(
        out,
        "  {label}call_site {}{} {}",
        scalar(signature),
        position(f.attributes.source_range.as_ref()),
        reference(f.id.as_str(), row.reference_width)
    );
    if row.call_targets.is_empty() {
        out.push_str("    binding: unknown\n");
    }
    for binding in &row.call_targets {
        let _ = writeln!(
            out,
            "    target: {} ({}){}",
            reference(&binding.target, row.reference_width),
            binding.status,
            external_note(binding.target_kind, binding.target_origin.as_ref())
        );
        let mut proof = public_value(serde_json::to_value(&binding.attributes)?, false);
        if let Some(fields) = proof.as_object_mut() {
            fields.remove("source_range");
        }
        compact_attributes(&mut proof);
        if let Some(fields) = proof.as_object_mut() {
            if binding.attributes.site_range == f.attributes.site_range {
                fields.remove("site_range");
            }
            if fields.get("dispatch_kind").is_some_and(Value::is_null) {
                fields.remove("dispatch_kind");
            }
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

fn empty_result_text(request: &TaskInput, result: &TaskResult) -> &'static str {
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
        .command
        .stages
        .last()
        .filter(|_| request.command.operation == Operation::Pipeline)
        .map_or(request.command.operation, |stage| stage.operation);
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
    request: &TaskInput,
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
    use codeana_model::{
        CallSiteLocation, DeliveryOptions, ExternalOriginKind, FactStatus, ModeledBinding,
        Recursion, TextLine,
    };

    #[test]
    fn graph_text_expands_within_each_path_and_world() -> Result<()> {
        let first = DispatchCandidate {
            site_evidence: None,
            wiring: vec![],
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
            from_name: None,
            to_name: None,
            reference_width: 0,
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
        let rendered = text(&TaskInput::default(), &result)?;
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
        assert!(b.contains("\"@1\" → [3]"));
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
                "caller": "caller",
                "attributes": attributes,
                "evidence_complete": true,
            }))?;
            Ok(Record::Fact(Box::new(FactRecord {
                reference_width: 0,
                fact,
                site_evidence: None,
                call_targets: Vec::new(),
                comment_hits: Vec::new(),
                depth: None,
                runtime_implementation: None,
            })))
        };
        let mut request = TaskInput {
            delivery: DeliveryOptions {
                format: Some(OutputFormat::CompactText),
                ..Default::default()
            },
            command: codeana_model::OperationArgs {
                operation: Operation::CallSites,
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

        request.command.operation = Operation::SearchText;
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
                from_name: None,
                to_name: None,
                reference_width: 0,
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
        let mut request = TaskInput {
            command: codeana_model::OperationArgs {
                operation: Operation::Calls,
                ..Default::default()
            },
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
            json["data"]["records"],
            Value::Array(records.iter().map(|r| r.wire().unwrap()).collect())
        );

        request.delivery.format = None;
        request.command.operation = Operation::Pipeline;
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
                "execution": "index build --prepare; external metadata only; no target compilation"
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
        let mut request = TaskInput {
            command: codeana_model::OperationArgs {
                operation: Operation::Doctor,
                ..Default::default()
            },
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
            "next: \"codeana-cli index build --prepare\"",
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
        assert_eq!(brief.matches("index build --prepare").count(), 1);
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
        assert_eq!(json["data"]["records"][0], report);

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
                "id": id, "kind": "call_site", "source": "A.java", "caller": "caller",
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
        let request = TaskInput {
            delivery: DeliveryOptions {
                format: Some(OutputFormat::CompactText),
                ..Default::default()
            },
            command: codeana_model::OperationArgs {
                operation: Operation::CallSites,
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
            String::from_utf8(record_text(&TaskInput::default(), fact.clone().into()).unwrap())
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
        assert_eq!(projected["name"], "greet");
        assert!(projected["attributes"].get("signature").is_none());
        let full = public_record(&Record::from(fact.clone()), true).unwrap();
        assert!(full["attributes"]["vendor"]["unknown"].is_null());
        assert_eq!(full["attributes"]["vendor"]["enabled"], false);
        let mut generic = fact;
        generic.signature = "p.A#greet(java.lang.Object)".into();
        let body =
            String::from_utf8(record_text(&TaskInput::default(), generic.into()).unwrap()).unwrap();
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
        let text = String::from_utf8(encode(&TaskInput::default(), &r).unwrap()).unwrap();
        assert!(text.contains("semantic: partial"));
        assert!(text.contains("delivery: page"));
        assert!(!text.contains("computation: limited"));
        assert!(text.ends_with("end\n"));
        let request = TaskInput {
            command: codeana_model::OperationArgs {
                operation: Operation::SearchCode,
                ..Default::default()
            },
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
