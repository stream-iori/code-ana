//! Stateful text grouping for one delivered page.
use super::{
    Assessment, CommentMatch, FactRecord, Map, SourceSnippet, TextMatch, Value, Write, action_text,
    block, call_sites, compact, compact_attributes, compact_call_site, compact_site_fields,
    declaration_attributes, doctor_readiness, empty_result_text, external_note, position,
    primary_extras, public_operation_record, public_record, public_value, read_basis_text, scalar,
    shared_call_path, value_text,
};
use anyhow::Result;
use codeana_model::{
    DeliveryState, ErrorCode, ExecutionState, FactKind, GateState, Operation, OutputFormat,
    PublicationState, Record, TaskInput, TaskResult,
};
use std::collections::BTreeMap;

type Rows<'a> = std::iter::Peekable<std::slice::Iter<'a, Record>>;

#[derive(Default)]
struct FactGroups<'a> {
    source_group: String,
    owner_group: String,
    world_group: String,
    site_group: Option<(&'a str, &'a str, &'a str)>,
    shared_site: Map<String, Value>,
}

pub(super) fn text_body(
    request: &TaskInput,
    result: &TaskResult,
    records: &[Record],
    footer: bool,
    numbered: bool,
    mut site_refs: BTreeMap<usize, BTreeMap<&str, String>>,
) -> Result<String> {
    let mut out = String::new();
    let show_revision = header(&mut out, request, result, footer);
    let mut groups = FactGroups::default();
    let mut caller_group = None;
    let mut caller_file = None;
    let compact = request.delivery.format() == OutputFormat::CompactText;
    let batch_world = (!footer && compact).then_some(request.command.world.as_str());
    let group_calls = (footer || compact)
        && matches!(
            request.command.operation,
            Operation::Calls | Operation::Pipeline
        );
    let compact_compare = request.command.operation == Operation::Compare && compact;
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
            groups.site_group = None;
        }
        match record {
            Record::Fact(row) => {
                groups.fact(&mut out, request, row, &label, compact, batch_world)?;
            }
            Record::SourceLink(link) => {
                let _ = writeln!(
                    out,
                    "origin {:?} {} -> {} {}",
                    link.input_rows,
                    scalar(link.call_site.as_deref().unwrap_or("")),
                    scalar(&link.target),
                    link.fragment
                        .as_deref()
                        .or(link.reason.as_deref())
                        .unwrap_or("unavailable")
                );
                if link.next.is_some() {
                    out.push_str("  next: refine the selector at this revision\n");
                }
            }
            Record::Source(s) => {
                source(&mut out, s, &mut records);
            }
            Record::Call(call) => {
                let width = if request.delivery.detail() {
                    0
                } else {
                    call.reference_width
                };
                let endpoint = |id: &str, name: Option<&str>| {
                    let reference = super::reference(id, width);
                    if let Some(name) = name
                        && name != id
                    {
                        format!("{} {reference}", scalar(name))
                    } else {
                        reference
                    }
                };
                if caller_group != Some(call.from.as_str()) {
                    caller_group = Some(call.from.as_str());
                    caller_file = None;
                    let _ = writeln!(out, "{}", endpoint(&call.from, call.from_name.as_deref()));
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
                    endpoint(&call.to, call.to_name.as_deref()),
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
                        .unwrap_or_else(|| super::reference(id, width))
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
                matches(&mut out, row, &mut records);
            }
            Record::Comment(row) => {
                comment(&mut out, row);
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
                display(&mut out, request, record)?;
            }
        }
    }
    if footer {
        append_footer(&mut out, request, result, compact_compare, show_revision);
    }
    Ok(out)
}

fn header(out: &mut String, request: &TaskInput, result: &TaskResult, footer: bool) -> bool {
    let graph_revision = result.revision.starts_with("rev_")
        && codeana_query::OPERATIONS.contains(&request.command.operation.as_str());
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
        read_basis_text(out, basis, "");
    }
    show_revision
}

impl<'a> FactGroups<'a> {
    fn fact(
        &mut self,
        out: &mut String,
        request: &TaskInput,
        row: &'a FactRecord,
        label: &str,
        compact: bool,
        batch_world: Option<&str>,
    ) -> Result<()> {
        let f = &row.fact;
        if compact && f.kind == FactKind::CallSite {
            return self.call_site(out, row, label, batch_world);
        }
        let world = f.owner.world.as_str();
        if self.world_group != world {
            self.world_group = world.to_owned();
            self.source_group.clear();
            self.owner_group.clear();
            if !world.is_empty() && batch_world != Some(world) {
                let _ = writeln!(out, "world: {}", scalar(world));
            }
        }
        if f.source != self.source_group {
            self.source_group = f.source.clone();
            self.owner_group.clear();
            if !f.source.is_empty() {
                let _ = writeln!(out, "{}", scalar(&f.source));
            }
        }
        let signature = super::projection::signature(f).unwrap_or_else(|| {
            if f.name.is_empty() {
                f.id.as_str()
            } else {
                &f.name
            }
        });
        if f.kind == FactKind::Declaration
            && !request.delivery.detail()
            && matches!(
                request.command.operation,
                Operation::SearchCode
                    | Operation::Structure
                    | Operation::Resolve
                    | Operation::Pipeline
            )
            && row.runtime_implementation.is_none()
            && row.comment_hits.is_empty()
        {
            let loc = f
                .attributes
                .name_range
                .as_ref()
                .or(f.attributes.declaration_range.as_ref())
                .or(f.attributes.source_range.as_ref());
            let level = row.depth.unwrap_or(0).min(32) as usize;
            let kind = f.attributes.element_kind().to_lowercase();
            let _ = write!(
                out,
                "  {}{label}{} {}{} {}",
                "  ".repeat(level),
                scalar(&kind),
                scalar(signature),
                position(loc),
                super::reference(f.id.as_str(), row.reference_width)
            );
            if !f.declaration_resolved {
                out.push_str(" unresolved");
            }
            if !f.evidence_complete {
                out.push_str(" partial");
            }
            if let Some(issue) = f.attributes.owner_issue.as_ref() {
                let _ = write!(out, " {}", scalar(issue));
            }
            out.push('\n');
            return Ok(());
        }
        let (owner, member) = signature.split_once('#').unwrap_or(("", signature));
        if !owner.is_empty() && owner != self.owner_group {
            self.owner_group = owner.to_owned();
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
        if request.command.operation == Operation::Resolve
            || (signature != f.id.as_str()
                && (matches!(f.kind, FactKind::CallSite | FactKind::Reference)
                    || !f.declaration_resolved
                    || request.delivery.detail()))
        {
            let _ = writeln!(out, "{indent}  id: {}", scalar(f.id.as_str()));
        }
        if f.kind == FactKind::CallSite {
            if !f.caller.is_empty() {
                let _ = writeln!(out, "{indent}  caller: {}", scalar(&f.caller));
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
                value_text(out, &proof, indent.len() + 4);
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
            if request.command.operation == Operation::Resolve
                && fields.get("id").and_then(Value::as_str) == Some(f.id.as_str())
            {
                fields.remove("id");
            }
        }
        if !request.delivery.detail() {
            compact_attributes(&mut attributes);
        }
        value_text(out, &attributes, indent.len() + 2);
        Ok(())
    }

    fn call_site(
        &mut self,
        out: &mut String,
        row: &'a FactRecord,
        label: &str,
        batch_world: Option<&str>,
    ) -> Result<()> {
        let f = &row.fact;
        let group = (f.owner.world.as_str(), f.source.as_str(), f.caller.as_str());
        if batch_world != Some(group.0)
            && self.site_group.is_none_or(|(world, _, _)| world != group.0)
        {
            let _ = writeln!(out, "world: {}", scalar(group.0));
        }
        if self
            .site_group
            .is_none_or(|(world, file, _)| (world, file) != (group.0, group.1))
        {
            let _ = writeln!(out, "file: {}", scalar(group.1));
        }
        if self.site_group != Some(group) {
            let _ = writeln!(
                out,
                "caller: {}",
                super::reference(group.2, row.reference_width)
            );
        }
        let site = compact_site_fields(f)?;
        let fields = compact::shared_site_fields(f, &site);
        if self.site_group != Some(group) || self.shared_site != fields {
            if !fields.is_empty() {
                out.push_str("  site-fields:\n");
                value_text(out, &Value::Object(fields.clone()), 4);
            } else if self.site_group == Some(group) && !self.shared_site.is_empty() {
                out.push_str("  site-fields: {}\n");
            }
            self.shared_site = fields;
        }
        self.site_group = Some(group);
        compact_call_site(out, row, label, site, &self.shared_site)?;
        Ok(())
    }
}

fn source(out: &mut String, s: &SourceSnippet, records: &mut Rows<'_>) {
    if let Some(id) = &s.fragment {
        let _ = writeln!(out, "fragment {id}");
    }
    let mut body = s.text.clone();
    let mut end = s.span.end;
    let mut range = s.range.clone();
    while let Some(Record::Source(next)) = records.peek() {
        if next.fragment != s.fragment
            || next.path != s.path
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
    block(out, &s.path, &position(range.as_ref()), &s.language, &body);
}

fn matches(out: &mut String, row: &TextMatch, records: &mut Rows<'_>) {
    let mut lines = std::collections::BTreeMap::new();
    let mut hits = vec![row.line];
    let add = |lines: &mut std::collections::BTreeMap<usize, String>, row: &TextMatch| {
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
        out,
        &row.path,
        &format!(" @{begin}–{end} matches:{}", compact::hit_ranges(&hits)),
        "",
        &body,
    );
}

fn comment(out: &mut String, row: &CommentMatch) {
    let c = &row.comment;
    block(
        out,
        &c.source_file,
        &format!(
            " @{}:{}–{}:{}",
            c.range.begin_line, c.range.begin_column, c.range.end_line, c.range.end_column
        ),
        "",
        &c.body,
    );
    for link in &row.links {
        if let Some(id) = &link.declaration {
            let _ = writeln!(out, "  {}: {}", link.relation.as_str(), scalar(id.as_str()));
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

fn display(out: &mut String, request: &TaskInput, record: &Record) -> Result<()> {
    let mut value = public_operation_record(request, record)?;
    if request.delivery.view == codeana_model::QueryView::Ids
        && let Some(id) = value["id"].as_str()
    {
        let _ = writeln!(out, "{}", scalar(id));
        return Ok(());
    }
    if request.delivery.view == codeana_model::QueryView::Count
        && let Some(n) = value["count"].as_u64()
    {
        let bound = if value["exact"] == true { "" } else { ">= " };
        let _ = writeln!(out, "count: {bound}{n}");
        return Ok(());
    }
    if request.command.operation == Operation::Index
        && !request.delivery.detail()
        && let Value::Object(fields) = &mut value
    {
        if !fields.get("facts").is_some_and(Value::is_number) {
            fields.remove("facts");
        }
        if fields
            .get("ack_warning")
            .is_some_and(|v| v.is_null() || v.as_str() == Some(""))
        {
            fields.remove("ack_warning");
        }
        if let Some(Value::Object(archive)) = fields.get_mut("source_archive") {
            archive.retain(|_, v| v.as_u64() != Some(0));
        }
        for key in [
            "revision",
            "mode",
            "statistics",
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
        match request.command.operation {
            Operation::Doctor => {
                doctor_readiness(out, fields);
                // Readiness and failures were printed above. Keep actionable warnings, not SDK inventories.
                for key in [
                    "effective",
                    "inspected_executable",
                    "java_bundle",
                    "go_worker",
                    "typescript_worker",
                    "python_worker",
                ] {
                    fields.remove(key);
                }
                if let Some(Value::Object(caps)) = fields.get_mut("capabilities") {
                    caps.retain(|key, _| matches!(key.as_str(), "java_index" | "auto_discovery"));
                }
                fields.retain(|_, value| {
                    !value.is_null() && !value.as_object().is_some_and(|o| o.is_empty())
                });
            }
            Operation::Gc | Operation::Recover => {
                fields.retain(|_, v| !v.as_array().is_some_and(|values| values.is_empty()));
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
    value_text(out, &value, 0);
    Ok(())
}

fn append_footer(
    out: &mut String,
    request: &TaskInput,
    result: &TaskResult,
    compact_compare: bool,
    show_revision: bool,
) {
    out.push_str(empty_result_text(request, result));
    if matches!(request.command.operation, Operation::Index)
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
        let mut seen = std::collections::BTreeSet::new();
        for reason in evidence
            .reasons
            .iter()
            .filter(|reason| seen.insert(*reason))
        {
            let _ = writeln!(out, "  {}", scalar(reason));
        }
    } else if !evidence.reasons.is_empty() {
        let mut seen = std::collections::BTreeSet::new();
        for reason in evidence
            .reasons
            .iter()
            .filter(|reason| seen.insert(*reason))
        {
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
        } else if !issue.enumeration && issue.limits.is_empty() {
            "unknown"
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::encode;
    use codeana_model::{
        CommentBasis, CommentFact, CommentHitRange, CommentKind, CommentLink, CommentRange,
        CommentRelation, Evidence, Output, QueryAction, SourceRange, Span, StageEvidence,
    };

    #[test]
    fn adjacent_source_snippets_keep_their_range_and_stop_at_a_hash_change() -> Result<()> {
        let snippet = |start, hash: &str, text: &str| {
            Record::Source(SourceSnippet {
                fragment: None,
                path: "p.rs".into(),
                hash: hash.into(),
                language: "rust".into(),
                text: text.into(),
                span: Span {
                    start,
                    end: start + 1,
                },
                range: Some(SourceRange {
                    begin_line: Some(1),
                    end_line: Some(1),
                    begin_column: Some(start as i64 + 1),
                    end_column: Some(start as i64 + 2),
                }),
            })
        };
        let rows = [
            snippet(0, "a", "x"),
            snippet(1, "a", "y"),
            snippet(2, "b", "z"),
        ];
        let result = TaskResult::success(Output::default());
        let body = text_body(
            &TaskInput::default(),
            &result,
            &rows,
            false,
            false,
            BTreeMap::new(),
        )?;
        assert_eq!(body.matches("p.rs").count(), 2);
        assert!(body.contains("@1:1–1:3") && body.contains("\nxy\n"));
        assert!(body.contains("@1:3–1:4") && body.contains("\nz\n"));
        Ok(())
    }

    #[test]
    fn incomplete_stage_without_a_budget_limit_is_unknown() -> Result<()> {
        let mut evidence = Evidence::complete();
        evidence.enumeration = false;
        evidence.stages.push(StageEvidence {
            stage: 1,
            operation: Operation::Dispatch,
            skipped: false,
            enumeration: false,
            semantic: false,
            limits: vec![],
            reasons: vec!["owner_unresolved".into()],
            next: None,
        });
        let result = TaskResult::success(Output {
            evidence,
            ..Default::default()
        });
        let text = String::from_utf8(encode(&TaskInput::default(), &result)?)?;
        assert!(
            text.contains("stage 1 dispatch: unknown owner_unresolved"),
            "{text}"
        );
        assert!(!text.contains("limited"));
        Ok(())
    }

    #[test]
    fn comment_text_keeps_link_and_hit_coordinates_with_stage_evidence() -> Result<()> {
        let range = CommentRange {
            byte_start: 0,
            byte_end: 4,
            begin_line: 2,
            begin_column: 3,
            end_line: 2,
            end_column: 7,
        };
        let row = CommentMatch {
            comment: CommentFact {
                id: "comment-a".into(),
                source_file: "a.rs".into(),
                source_hash: "hash".into(),
                module: "m".into(),
                scope: "MAIN".into(),
                world: "world".into(),
                language: "rust".into(),
                provider: "rust".into(),
                producer: "rust".into(),
                kind: CommentKind::Doc,
                range: range.clone(),
                body: "note".into(),
                body_map: vec![],
                rule_version: "1".into(),
            },
            hits: vec![CommentHitRange {
                body_start: 0,
                body_end: 4,
                source: range.clone(),
            }],
            links: vec![CommentLink {
                comment: "comment-a".into(),
                relation: CommentRelation::Documents,
                declaration: Some("target".into()),
                range,
                basis: CommentBasis::LanguageRule,
                rule_version: "1".into(),
            }],
        };
        let mut evidence = Evidence::complete();
        evidence.enumeration = false;
        evidence.limits.push("work".into());
        evidence.stages.push(StageEvidence {
            stage: 1,
            operation: Operation::SearchComments,
            skipped: false,
            enumeration: false,
            semantic: true,
            limits: vec!["work".into()],
            reasons: vec![],
            next: Some(QueryAction::RetryPlan),
        });
        let result = TaskResult::success(Output {
            records: vec![Record::Comment(Box::new(row))],
            evidence,
            ..Default::default()
        });
        let value = String::from_utf8(encode(&TaskInput::default(), &result)?)?;
        for expected in [
            "a.rs @2:3–2:7",
            "note",
            "documents: target",
            "hit: 2:3–2:7",
            "stage 1 search-comments: limited work",
        ] {
            assert!(value.contains(expected), "{value}");
        }
        Ok(())
    }
}
