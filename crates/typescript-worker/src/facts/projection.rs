use super::{
    Input,
    quality::{CAPABILITIES, NOT_ANALYZED, Quality},
};
use anyhow::{Context, Result, ensure};
use codeana_contracts::{
    graph::Row,
    graph_rows::{
        CommentLinkRow, CommentRow, CoverageRow, DeclarationRow, DiagnosticRow, EdgeRow, GraphRow,
        NodeRow, ProjectMetaRow, ProviderRow,
    },
    protobuf::typescript::v1 as p,
};
use codeana_model::{
    CommentBodySegment, CommentFact, CommentKind, CommentRange, ExternalTargetEvidence,
    SourcePositions, source_positions::SourceLineBreaks,
};
use serde_json::json;
use std::{cell::OnceCell, collections::BTreeMap};

// The compiler selects declarations and bodies. The host only accepts
// combinations the compiler can emit, preserving the selected overload.
#[derive(Clone, Copy, Debug)]
pub(super) enum CallBinding {
    Internal,
    External,
    Dynamic,
    Unresolved,
}

impl CallBinding {
    fn validate(c: &p::CallFact) -> Result<Self> {
        let internal = !c.target.is_empty() && !c.selected_declaration.is_empty();
        let external = !c.external.is_empty() && c.external_evidence.is_some();
        let no_internal = c.target.is_empty() && c.selected_declaration.is_empty();
        let no_external = c.external.is_empty() && c.external_evidence.is_none();
        match (c.target_kind.as_str(), c.reason.as_str()) {
            (
                "implementation",
                "selected_constructor_body"
                | "inline_callable_body"
                | "immutable_callable_initializer"
                | "function_symbol_unique_body"
                | "method_symbol_unique_body",
            ) if internal && no_external => Ok(Self::Internal),
            (
                "declaration",
                "implicit_constructor_declaration"
                | "selected_signature"
                | "multiple_implementations",
            ) if internal && no_external && c.target == c.selected_declaration => {
                Ok(Self::Internal)
            }
            (
                "external",
                "captured_external_declaration" | "implicit_constructor_external_declaration",
            ) if no_internal && external => Ok(Self::External),
            ("unknown", "dynamic_property" | "dynamic_callee_type")
                if no_internal && no_external =>
            {
                Ok(Self::Dynamic)
            }
            ("unknown", "call_type_error" | "unresolved_signature")
                if no_internal && no_external =>
            {
                Ok(Self::Unresolved)
            }
            _ => anyhow::bail!("TYPESCRIPT_CALL_BINDING_INVALID"),
        }
    }
    fn resolution(self) -> &'static str {
        match self {
            Self::Internal => "exact",
            Self::External => "external",
            Self::Dynamic | Self::Unresolved => "unresolved",
        }
    }
    pub(super) fn coverage_gap(self) -> bool {
        matches!(self, Self::Unresolved)
    }
}

const PRODUCER: &str = "typescript-core";
const COMMENT_RULE: &str = "typescript-go-comments-v1";
type Emit<'a> = dyn FnMut(Row) -> Result<()> + 'a;

fn value(text: &str) -> Option<String> {
    Some(text.to_owned())
}
fn optional(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_owned())
}
fn external_evidence(
    id: &str,
    fact: Option<&p::ExternalSymbolFact>,
) -> Result<ExternalTargetEvidence> {
    let fact = fact.context("TYPESCRIPT_EXTERNAL_EVIDENCE_REQUIRED")?;
    ensure!(
        fact.id == id
            && fact.sha256.len() == 64
            && fact.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
        "TYPESCRIPT_EXTERNAL_EVIDENCE_IDENTITY"
    );
    Ok(serde_json::from_value(json!({
        "target_kind": fact.kind,
        "target_origin": {
            "kind": fact.origin_kind,
            "identity": optional(&fact.origin_identity),
            "sha256": fact.sha256,
        }
    }))?)
}
fn provider(language: &str) -> String {
    format!("{PRODUCER}:{language}")
}
fn language(tag: i32) -> Result<&'static str> {
    match p::SourceLanguage::try_from(tag)? {
        p::SourceLanguage::Javascript => Ok("javascript"),
        p::SourceLanguage::Typescript => Ok("typescript"),
        _ => anyhow::bail!("TYPESCRIPT_FACT_LANGUAGE"),
    }
}
fn type_kind(kind: &str) -> Option<String> {
    matches!(kind, "class" | "interface" | "enum").then(|| kind.to_owned())
}

struct Source<'a> {
    text: &'a str,
    file: &'a p::FileIdentity,
    language: &'static str,
    positions: OnceCell<SourcePositions>,
}

impl Source<'_> {
    fn range(&self, range: Option<&p::ByteRange>) -> Result<CommentRange> {
        let range = range.context("TYPESCRIPT_FACT_RANGE_REQUIRED")?;
        ensure!(
            range.start <= range.end && range.end <= self.text.len() as u64,
            "TYPESCRIPT_FACT_RANGE"
        );
        let charge = |_, _| Ok(());
        if self.positions.get().is_none() {
            let index = SourcePositions::new(self.text, SourceLineBreaks::EcmaScript, &charge)?;
            let _ = self.positions.set(index);
        }
        let index = self.positions.get().context("TYPESCRIPT_FACT_POSITIONS")?;
        let (begin_line, begin_column) =
            index.position(self.text, range.start as usize, &charge)?;
        let (end_line, end_column) = index.position(self.text, range.end as usize, &charge)?;
        Ok(CommentRange {
            byte_start: range.start,
            byte_end: range.end,
            begin_line,
            begin_column,
            end_line,
            end_column,
        })
    }
}

fn location(file: &str, r: &CommentRange) -> String {
    format!(
        "{file}:{}:{}:{}:{}",
        r.begin_line, r.begin_column, r.end_line, r.end_column
    )
}

pub(super) struct Projection<'a> {
    input: &'a Input<'a>,
    sources: BTreeMap<&'a str, Source<'a>>,
    quality: BTreeMap<&'a str, Quality>,
    ids: BTreeMap<String, usize>,
    declarations: Vec<p::DeclarationFact>,
    phase: u8,
}

impl<'a> Projection<'a> {
    pub fn new(input: &'a Input<'a>) -> Result<Self> {
        let mut sources = BTreeMap::new();
        let mut quality = BTreeMap::new();
        for frozen in &input.project.files {
            let file = frozen.file.as_ref().context("TYPESCRIPT_FACT_INPUT")?;
            if file.role != p::FileRole::Publish as i32 {
                continue;
            }
            let path = file
                .path
                .strip_prefix(input.publication_root)
                .and_then(|path| path.strip_prefix('/'))
                .filter(|path| codeana_model::safe_path(path))
                .context("TYPESCRIPT_FACT_PUBLICATION_PATH")?;
            ensure!(
                sources
                    .insert(
                        path,
                        Source {
                            text: std::str::from_utf8(&frozen.content)?,
                            file,
                            language: language(file.language)?,
                            positions: OnceCell::new(),
                        }
                    )
                    .is_none(),
                "TYPESCRIPT_FACT_DUPLICATE_SOURCE"
            );
            quality.insert(path, Quality::default());
        }
        Ok(Self {
            input,
            sources,
            quality,
            ids: BTreeMap::new(),
            declarations: Vec::new(),
            phase: 0,
        })
    }

    fn languages(&self) -> Result<&[i32]> {
        Ok(&self
            .input
            .project
            .context
            .as_ref()
            .context("TYPESCRIPT_FACT_CONTEXT")?
            .publish_languages)
    }

    pub fn providers(&self, emit: &mut Emit<'_>) -> Result<()> {
        for &tag in self.languages()? {
            let lang = language(tag)?;
            emit(ProviderRow {
                provider_id: Some(provider(lang)), language: value(lang),
                provider_version: value(self.input.compiler_version),
                operations: value(r#"["declarations","references","calls","imports","exports","heritage","jsx_components","comments"]"#),
                limitations: value(r#"["runtime_dispatch_unsupported","tagged_templates_unsupported"]"#),
                profile_hash: value(self.input.profile),
            }.into_row(""))?;
        }
        Ok(())
    }

    pub fn record(&mut self, record: p::fact::Record, emit: &mut Emit<'_>) -> Result<()> {
        use p::fact::Record::*;
        let phase = match &record {
            Declaration(_) => 0,
            Reference(_) => 1,
            Call(_) => 2,
            Comment(_) => 3,
            Diagnostic(_) => 4,
        };
        ensure!(phase >= self.phase, "TYPESCRIPT_FACT_ORDER");
        if self.phase == 0 && phase > 0 {
            self.emit_declarations(emit)?;
        }
        self.phase = phase;
        match record {
            Declaration(d) => {
                self.quality
                    .get_mut(d.file.as_str())
                    .context("TYPESCRIPT_FACT_SOURCE")?
                    .declaration(&d);
                ensure!(
                    !d.id.is_empty()
                        && self
                            .ids
                            .insert(d.id.clone(), self.declarations.len())
                            .is_none(),
                    "TYPESCRIPT_FACT_DECLARATION_ID"
                );
                self.declarations.push(d);
                Ok(())
            }
            Reference(r) => {
                self.quality
                    .get_mut(r.file.as_str())
                    .context("TYPESCRIPT_FACT_SOURCE")?
                    .reference(&r);
                self.reference(r, emit)
            }
            Call(c) => {
                let binding = CallBinding::validate(&c)?;
                self.quality
                    .get_mut(c.file.as_str())
                    .context("TYPESCRIPT_FACT_SOURCE")?
                    .call(binding);
                self.call(c, binding, emit)
            }
            Comment(c) => self.comment(c, emit),
            Diagnostic(d) => {
                if d.file.is_empty() {
                    for quality in self.quality.values_mut() {
                        quality.diagnostic(&d);
                    }
                } else {
                    self.quality
                        .get_mut(d.file.as_str())
                        .context("TYPESCRIPT_FACT_SOURCE")?
                        .diagnostic(&d);
                }
                self.diagnostic(d, emit)
            }
        }
    }

    fn source(&self, file: &str) -> Result<&Source<'_>> {
        self.sources.get(file).context("TYPESCRIPT_FACT_SOURCE")
    }

    fn declaration(&self, id: &str) -> Result<&p::DeclarationFact> {
        self.ids
            .get(id)
            .map(|&index| &self.declarations[index])
            .context("TYPESCRIPT_FACT_ENDPOINT")
    }

    fn emit_declarations(&self, emit: &mut Emit<'_>) -> Result<()> {
        for d in &self.declarations {
            let source = self.source(&d.file)?;
            let f = source.file;
            let r = source.range(d.span.as_ref())?;
            let name = source.range(d.name_span.as_ref())?;
            let n = if name.byte_start == name.byte_end {
                &r
            } else {
                &name
            };
            let parent = if d.parent.is_empty() {
                None
            } else {
                let parent = self.declaration(&d.parent)?;
                ensure!(parent.file == d.file, "TYPESCRIPT_FACT_PARENT_SOURCE");
                type_kind(&parent.kind).map(|_| parent.id.clone())
            };
            let metadata = json!({
                "ts_symbol_group": d.symbol_group, "value_space": d.value_space,
                "type_space": d.type_space, "namespace_space": d.namespace_space,
                "implementation": d.implementation, "parameter_property": d.parameter_property,
                "declaration_file": d.declaration_file, "byte_start": r.byte_start,
                "byte_end": r.byte_end, "name_byte_start": name.byte_start, "name_byte_end": name.byte_end,
            }).to_string();
            emit(
                NodeRow {
                    id: value(&d.id),
                    symbol_id: value(&d.id),
                    domain: value("language"),
                    language: value(source.language),
                    provider_id: Some(provider(source.language)),
                    entity_kind: value("declaration"),
                    language_kind: value(&d.kind),
                    label: value(&d.name),
                    kind: value(&d.kind),
                    qualified_name: value(&d.qualified_name),
                    source_file: value(&d.file),
                    source_location: Some(location(&d.file, n)),
                    begin_line: Some(n.begin_line.into()),
                    begin_column: Some(n.begin_column.into()),
                    end_line: Some(n.end_line.into()),
                    end_column: Some(n.end_column.into()),
                    source_ordinal: Some(0),
                    module: value(&f.module),
                    scope: value(&f.scope),
                    metadata: Some(metadata),
                    producer_id: value(PRODUCER),
                    ..Default::default()
                }
                .into_row(&f.world),
            )?;
            emit(
                DeclarationRow {
                    symbol_id: value(&d.id),
                    domain: value("language"),
                    language: value(source.language),
                    provider_id: Some(provider(source.language)),
                    entity_kind: value("declaration"),
                    language_kind: value(&d.kind),
                    qualified_name: value(&d.qualified_name),
                    label: value(&d.name),
                    kind: value(&d.kind),
                    declaration_kind: value(&d.kind),
                    type_kind: type_kind(&d.kind),
                    visibility: value(&d.visibility),
                    modifiers: value("[]"),
                    declared_modifiers: value("[]"),
                    implicit_modifiers: value("[]"),
                    direct_member: Some(i64::from(parent.is_some())),
                    declaring_type: parent,
                    source_file: value(&d.file),
                    source_location: Some(location(&d.file, &r)),
                    begin_line: Some(r.begin_line.into()),
                    begin_column: Some(r.begin_column.into()),
                    end_line: Some(r.end_line.into()),
                    end_column: Some(r.end_column.into()),
                    module: value(&f.module),
                    scope: value(&f.scope),
                    nesting_depth: Some(d.depth.into()),
                    synthetic: Some(d.synthetic.into()),
                    binding_resolved: Some(d.resolved.into()),
                    producer_id: value(PRODUCER),
                    ..Default::default()
                }
                .into_row(&f.world),
            )?;
        }
        for d in &self.declarations {
            if !d.parent.is_empty() {
                self.edge(
                    &d.file,
                    &d.parent,
                    d.name_span.as_ref(),
                    Edge {
                        target: &d.id,
                        relation: "CONTAINS",
                        role: "lexical",
                        resolution: "exact",
                        metadata: "{}",
                        ..Default::default()
                    },
                    emit,
                )?;
            }
        }
        Ok(())
    }

    fn edge(
        &self,
        file: &str,
        owner: &str,
        span: Option<&p::ByteRange>,
        e: Edge<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<()> {
        ensure!(
            self.declaration(owner)?.file == file,
            "TYPESCRIPT_FACT_OWNER_SOURCE"
        );
        if !e.target.is_empty() {
            self.declaration(e.target)?;
        }
        let source = self.source(file)?;
        let f = source.file;
        let r = source.range(span)?;
        emit(
            EdgeRow {
                source_ref: value(owner),
                target_ref: optional(e.target),
                external_target_fqn: optional(e.external),
                external_target_symbol: optional(e.external),
                external_target_language: e
                    .external
                    .starts_with("typescript-lib/")
                    .then(|| "typescript".into()),
                external_target_provider_id: (!e.external.is_empty()).then(|| PRODUCER.into()),
                relation: value(e.relation),
                semantic: optional(e.role),
                mechanism: value("typescript-checker"),
                language: value(source.language),
                provider_id: Some(provider(source.language)),
                call_kind: optional(e.kind),
                confidence: value(if e.resolution == "exact" {
                    "EXTRACTED"
                } else {
                    "UNRESOLVED"
                }),
                resolution: value(e.resolution),
                is_external: Some(e.target.is_empty().into()),
                source_file: value(file),
                source_location: Some(location(file, &r)),
                begin_line: Some(r.begin_line.into()),
                begin_column: Some(r.begin_column.into()),
                end_line: Some(r.end_line.into()),
                end_column: Some(r.end_column.into()),
                source_ordinal: Some(e.ordinal.try_into()?),
                metadata: value(e.metadata),
                source_module: value(&f.module),
                source_scope: value(&f.scope),
                source_is_key: Some(1),
                target_is_key: Some(1),
                resolved_source: value(owner),
                resolved_target: optional(e.target),
                producer_id: value(PRODUCER),
                ..Default::default()
            }
            .into_row(&f.world),
        )
    }

    fn reference(&self, r: p::ReferenceFact, emit: &mut Emit<'_>) -> Result<()> {
        if !r.caller.is_empty() {
            self.declaration(&r.caller)?;
        }
        let span = r.span.as_ref().context("TYPESCRIPT_FACT_RANGE_REQUIRED")?;
        let mut details = json!({"ts_reference_id": r.id, "role": r.role, "export_name": r.name,
            "byte_start": span.start, "byte_end": span.end, "enclosing_callable": r.caller});
        let metadata = if r.targets.is_empty() && !r.external.is_empty() {
            String::new()
        } else {
            details.to_string()
        };
        let relation = match r.role.as_str() {
            "write" => "WRITES",
            "read_write" => "READS_WRITES",
            "read" => "READS",
            "type" => "USES_TYPE",
            "extends" => "EXTENDS",
            "implements" => "IMPLEMENTS",
            "imports"
            | "imports_type"
            | "imports_module"
            | "imports_module_type"
            | "imports_module_commonjs" => "IMPORTS",
            "exports"
            | "exports_type"
            | "exports_module"
            | "exports_module_type"
            | "exports_symbol" => "EXPORTS",
            _ => "REFERENCES",
        };
        let edge = Edge {
            relation,
            role: &r.role,
            metadata: &metadata,
            ..Default::default()
        };
        if r.targets.is_empty() && r.external.is_empty() {
            self.edge(
                &r.file,
                &r.source,
                Some(span),
                Edge {
                    resolution: "unresolved",
                    ..edge
                },
                emit,
            )?;
        }
        for (ordinal, target) in r.targets.iter().enumerate() {
            self.edge(
                &r.file,
                &r.source,
                Some(span),
                Edge {
                    target,
                    resolution: "exact",
                    ordinal: ordinal as u64,
                    ..edge
                },
                emit,
            )?;
        }
        ensure!(
            r.external.len() == r.external_evidence.len(),
            "TYPESCRIPT_EXTERNAL_EVIDENCE_COUNT"
        );
        for (ordinal, (external, evidence)) in
            r.external.iter().zip(&r.external_evidence).enumerate()
        {
            details["external_target_evidence"] =
                json!(external_evidence(external, Some(evidence))?);
            self.edge(
                &r.file,
                &r.source,
                Some(span),
                Edge {
                    external,
                    resolution: "external",
                    ordinal: ordinal as u64,
                    metadata: &details.to_string(),
                    ..edge
                },
                emit,
            )?;
        }
        Ok(())
    }

    fn call(&self, c: p::CallFact, binding: CallBinding, emit: &mut Emit<'_>) -> Result<()> {
        if !c.selected_declaration.is_empty() {
            self.declaration(&c.selected_declaration)?;
        }
        let span = c.span.as_ref().context("TYPESCRIPT_FACT_RANGE_REQUIRED")?;
        let mut metadata = json!({"ts_call_id": c.id, "target_kind": c.target_kind,
            "selected_declaration": c.selected_declaration, "binding_reason": c.reason,
            "syntax_kind": c.syntax_kind, "byte_start": span.start, "byte_end": span.end});
        if !c.external.is_empty() {
            metadata["external_target_evidence"] = json!(external_evidence(
                &c.external,
                c.external_evidence.as_ref()
            )?);
        }
        let resolution = binding.resolution();
        self.edge(
            &c.file,
            &c.caller,
            Some(span),
            Edge {
                target: &c.target,
                external: &c.external,
                relation: "CALLS",
                role: &c.target_kind,
                kind: "STATIC",
                resolution,
                ordinal: c.ordinal,
                metadata: &metadata.to_string(),
            },
            emit,
        )
    }

    fn comment(&self, c: p::CommentFact, emit: &mut Emit<'_>) -> Result<()> {
        let source = self.source(&c.file)?;
        let f = source.file;
        let range = source.range(c.span.as_ref())?;
        let mut body_map = Vec::with_capacity(c.body_map.len());
        for s in c.body_map {
            ensure!(
                s.body_start <= s.body_end
                    && s.body_end <= c.body.len() as u64
                    && c.body.is_char_boundary(s.body_start as usize)
                    && c.body.is_char_boundary(s.body_end as usize)
                    && range.byte_start <= s.source_start
                    && s.source_start <= s.source_end
                    && s.source_end <= range.byte_end
                    && source.text.is_char_boundary(s.source_start as usize)
                    && source.text.is_char_boundary(s.source_end as usize),
                "TYPESCRIPT_FACT_COMMENT_MAP"
            );
            body_map.push(CommentBodySegment {
                body_start: s.body_start,
                body_end: s.body_end,
                source_start: s.source_start,
                source_end: s.source_end,
            });
        }
        let mut comment = CommentFact {
            id: String::new().into(),
            source_file: c.file,
            source_hash: f.sha256.clone(),
            module: f.module.clone(),
            scope: f.scope.clone(),
            world: f.world.as_str().into(),
            language: source.language.into(),
            provider: provider(source.language),
            producer: PRODUCER.into(),
            kind: match c.kind.as_str() {
                "line" => CommentKind::Line,
                "block" => CommentKind::Block,
                "doc" => CommentKind::Doc,
                _ => anyhow::bail!("TYPESCRIPT_FACT_COMMENT_KIND"),
            },
            range,
            body: c.body,
            body_map,
            rule_version: COMMENT_RULE.into(),
        };
        comment.id = comment.expected_id();
        emit(CommentRow::try_from(&comment)?.into_row(&f.world))?;
        for (relation, id) in c.documents.iter().map(|id| ("documents", id)).chain(
            (!c.enclosing_callable.is_empty())
                .then_some(("enclosing_callable", &c.enclosing_callable)),
        ) {
            ensure!(
                self.declaration(id)?.file == comment.source_file,
                "TYPESCRIPT_FACT_COMMENT_OWNER"
            );
            let r = &comment.range;
            emit(
                CommentLinkRow {
                    comment_id: value(comment.id.as_str()),
                    relation: value(relation),
                    declaration_id: value(id),
                    source_file: value(&comment.source_file),
                    module: value(&f.module),
                    scope: value(&f.scope),
                    byte_start: Some(r.byte_start.try_into()?),
                    byte_end: Some(r.byte_end.try_into()?),
                    begin_line: Some(r.begin_line.into()),
                    begin_column: Some(r.begin_column.into()),
                    end_line: Some(r.end_line.into()),
                    end_column: Some(r.end_column.into()),
                    basis: value("language_rule"),
                    rule_version: value(COMMENT_RULE),
                }
                .into_row(&f.world),
            )?;
        }
        Ok(())
    }

    fn diagnostic(&self, d: p::DiagnosticFact, emit: &mut Emit<'_>) -> Result<()> {
        let (world, lang, module, scope, r) = if d.file.is_empty() {
            ensure!(d.span.is_none(), "TYPESCRIPT_FACT_GLOBAL_RANGE");
            (
                "",
                language(
                    *self
                        .languages()?
                        .first()
                        .context("TYPESCRIPT_FACT_LANGUAGE")?,
                )?,
                None,
                None,
                CommentRange {
                    byte_start: 0,
                    byte_end: 0,
                    begin_line: 0,
                    begin_column: 0,
                    end_line: 0,
                    end_column: 0,
                },
            )
        } else {
            let source = self.source(&d.file)?;
            let f = source.file;
            (
                f.world.as_str(),
                source.language,
                optional(&f.module),
                optional(&f.scope),
                source.range(d.span.as_ref())?,
            )
        };
        let details = json!({"compiler_code": d.code, "byte_start": r.byte_start, "byte_end": r.byte_end,
            "begin_line": r.begin_line, "begin_column": r.begin_column, "end_line": r.end_line, "end_column": r.end_column}).to_string();
        emit(
            DiagnosticRow {
                severity: Some(d.severity),
                code: Some(d.code),
                phase: Some(d.phase),
                source_file: optional(&d.file),
                module,
                scope,
                symbol: None,
                language: value(lang),
                provider_id: Some(provider(lang)),
                provider_reason: value(&d.message),
                reason_code: Some(d.reason),
                sample_details: Some(details),
                occurrence_count: Some(1),
                sample: Some(d.message),
            }
            .into_row(world),
        )
    }

    pub fn finish(self, emit: &mut Emit<'_>) -> Result<()> {
        if self.phase == 0 {
            self.emit_declarations(emit)?;
        }
        for (path, q) in self.quality {
            let source = &self.sources[path];
            let f = source.file;
            for cap in CAPABILITIES {
                let (status, counts) = q.coverage(cap);
                emit(
                    CoverageRow {
                        source_file: value(path),
                        module: value(&f.module),
                        scope: value(&f.scope),
                        language: value(source.language),
                        provider_id: Some(provider(source.language)),
                        capability: value(cap),
                        status: value(status),
                        occurrences: Some(counts.values().sum()),
                        groups_count: Some(counts.len() as i64),
                        codes: Some(serde_json::to_string(&counts.keys().collect::<Vec<_>>())?),
                        code_counts: Some(serde_json::to_string(&counts)?),
                        details_truncated: Some(0),
                    }
                    .into_row(&f.world),
                )?;
            }
            if !q.analyzed {
                emit(
                    DiagnosticRow {
                        severity: value("warning"),
                        code: value(NOT_ANALYZED),
                        phase: value("backend"),
                        source_file: value(path),
                        module: value(&f.module),
                        scope: value(&f.scope),
                        language: value(source.language),
                        provider_id: Some(provider(source.language)),
                        provider_reason: value(
                            "Published input is not part of the captured compiler Program",
                        ),
                        reason_code: value(NOT_ANALYZED),
                        occurrence_count: Some(1),
                        sample: value(path),
                        ..Default::default()
                    }
                    .into_row(&f.world),
                )?;
            }
        }
        emit(
            ProjectMetaRow {
                key: value("graph_semantics_version"),
                value: Some(codeana_model::GRAPH_SEMANTICS_VERSION.to_string()),
            }
            .into_row(""),
        )
    }
}

#[derive(Default, Clone, Copy)]
struct Edge<'a> {
    target: &'a str,
    external: &'a str,
    relation: &'a str,
    role: &'a str,
    kind: &'a str,
    resolution: &'a str,
    ordinal: u64,
    metadata: &'a str,
}

#[cfg(test)]
mod call_tests {
    use super::*;

    #[test]
    fn unknown_call_reasons_preserve_different_coverage() {
        for (reason, status) in [
            ("dynamic_property", "complete"),
            ("dynamic_callee_type", "complete"),
            ("call_type_error", "partial"),
            ("unresolved_signature", "partial"),
        ] {
            let mut call = p::CallFact {
                target_kind: "unknown".into(),
                reason: reason.into(),
                ..Default::default()
            };
            let binding = CallBinding::validate(&call).unwrap();
            let mut quality = Quality::default();
            quality.analyzed = true;
            quality.call(binding);
            assert_eq!(binding.resolution(), "unresolved");
            assert_eq!(quality.coverage("CALLS").0, status);
            assert_eq!(quality.coverage("AGGREGATE").0, status);
            assert_eq!(quality.coverage("REFERENCES").0, "complete");
            call.target = "not-a-target".into();
            assert!(CallBinding::validate(&call).is_err());
        }
    }
    #[test]
    fn overload_may_select_a_different_signature_but_cannot_mix_targets() {
        let mut call = p::CallFact {
            target_kind: "implementation".into(),
            target: "body".into(),
            selected_declaration: "signature".into(),
            reason: "function_symbol_unique_body".into(),
            ..Default::default()
        };
        assert_eq!(CallBinding::validate(&call).unwrap().resolution(), "exact");
        call.external = "ambiguous".into();
        assert!(CallBinding::validate(&call).is_err());
        call.external.clear();
        call.target_kind = "declaration".into();
        call.reason = "selected_signature".into();
        assert!(CallBinding::validate(&call).is_err());
        call.target.clone_from(&call.selected_declaration);
        assert!(CallBinding::validate(&call).is_ok());
    }
}
