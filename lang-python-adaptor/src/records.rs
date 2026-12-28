//! Python facts mapped to the existing typed GRA1 contract.
use crate::{Declaration, Target, facade::Attribution, frozen::WorldAnalysis};
use anyhow::{Result, ensure};
use codeana_contracts::{
    graph::Row,
    graph_rows::{
        CommentLinkRow, CommentRow, CoverageRow, DeclarationRow, DiagnosticRow, EdgeRow, GraphRow,
        NodeRow, ProjectMetaRow, ProviderRow,
    },
};
use codeana_model::{
    AnalysisContext, DomainError, ExternalOrigin, ExternalOriginKind, ExternalTargetEvidence,
    Manifest, SourcePositions, key, python::PRODUCER, source_positions::SourceLineBreaks,
};
use serde::Serialize;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

fn id(world: &str, declaration: &Declaration) -> String {
    key(
        "python-declaration",
        &[
            world,
            &declaration.path,
            &declaration.kind,
            &declaration.start.to_string(),
            &declaration.name,
        ],
    )
}

struct SourceText<'a> {
    text: &'a str,
    positions: SourcePositions,
    budget: &'a AnalysisContext,
}

impl<'a> SourceText<'a> {
    fn new(text: &'a str, budget: &'a AnalysisContext) -> Result<Self> {
        let positions = SourcePositions::new(text, SourceLineBreaks::Standard, &|work, bytes| {
            budget.charge(work, 0, bytes).map_err(DomainError::analysis)
        })?;
        Ok(Self {
            text,
            positions,
            budget,
        })
    }

    fn position(&self, offset: u32) -> Result<(u32, u32)> {
        let offset = offset as usize;
        ensure!(
            offset <= self.text.len() && self.text.is_char_boundary(offset),
            "PYTHON_SOURCE_OFFSET"
        );
        Ok(self.positions.position(self.text, offset, &|work, bytes| {
            self.budget
                .charge(work, 0, bytes)
                .map_err(DomainError::analysis)
        })?)
    }
}

#[cfg(test)]
mod source_text_tests {
    use super::*;

    #[test]
    fn source_positions_reject_split_characters_and_preserve_mixed_line_breaks() -> Result<()> {
        let text = "# 😀\r\ndef run():\r    pass\n";
        let budget = AnalysisContext::new(Default::default(), None)?;
        let source = SourceText::new(text, &budget)?;
        let emoji = text.find('😀').unwrap() as u32;
        let pass = text.find("pass").unwrap() as u32;
        assert_eq!(source.position(emoji + 4)?, (1, 5));
        assert_eq!(source.position(pass)?, (3, 5));
        assert!(source.position(emoji + 1).is_err());
        budget.cancel();
        assert!(source.position(pass).is_err());
        assert!(SourceText::new(text, &budget).is_err());
        Ok(())
    }
}

// Region starts may coincide with a name or another region (e.g. a lambda default).
type Anchor<'a> = (&'a str, u32, &'a str);
struct Rows<'a> {
    input: &'a WorldAnalysis,
    world: String,
    declarations: BTreeMap<Anchor<'a>, (&'a Declaration, String)>,
    texts: BTreeMap<&'a str, SourceText<'a>>,
    hashes: BTreeMap<&'a str, &'a str>,
}

#[derive(Clone, Copy)]
enum Endpoint<'a> {
    Internal(&'a str),
    MissingInternal,
    External(&'a Target),
    Unknown,
}

impl Rows<'_> {
    fn endpoint<'a>(&'a self, target: &'a Target) -> Endpoint<'a> {
        let path = target.path.as_str();
        let offset = if (target.start, target.end) == (0, 0) {
            u32::MAX
        } else {
            target.start
        };
        match self.declarations.get(&(path, offset, "")) {
            Some((_, id)) => Endpoint::Internal(id),
            None if self.declarations.contains_key(&(path, u32::MAX, "")) => {
                Endpoint::MissingInternal
            }
            None => Endpoint::External(target),
        }
    }

    fn owner<'b>(
        &'b self,
        path: &'b str,
        start: u32,
        end: u32,
    ) -> Option<(&'b Declaration, &'b str)> {
        self.declarations
            .range((path, 0, "")..=(path, u32::MAX, ""))
            .map(|(_, value)| value)
            .filter(|(d, _)| {
                matches!(
                    d.kind.as_str(),
                    "module" | "class" | "function" | "source_region"
                ) && d.body_start <= start
                    && d.body_end >= end
            })
            .min_by_key(|(d, _)| {
                (
                    d.kind == "module",
                    d.body_end - d.body_start,
                    d.kind != "source_region",
                )
            })
            .map(|(d, id)| (*d, id.as_str()))
    }

    fn edge(
        &self,
        location: (&str, &str, (u32, u32)),
        relation: &str,
        target: Endpoint<'_>,
        syntax: &str,
        possible: bool,
        reasons: &[String],
    ) -> Result<Row> {
        let (source, file, range) = location;
        let (resolved, external) = match target {
            Endpoint::Internal(id) => (Some(id), None),
            Endpoint::External(symbol) => (None, Some(symbol)),
            Endpoint::MissingInternal | Endpoint::Unknown => (None, None),
        };
        let unresolved = resolved.is_none() && external.is_none();
        let mut metadata = json!({"python_unknown_reasons":reasons});
        if let Some(external) = external {
            let kind = if external.path.ends_with(".pyi") {
                ExternalOriginKind::PythonStub
            } else {
                ExternalOriginKind::PythonModule
            };
            metadata["external_target_evidence"] = json!(ExternalTargetEvidence {
                target_kind: external.kind,
                target_origin: ExternalOrigin {
                    kind,
                    identity: Some(external.module.clone()),
                    sha256: self
                        .hashes
                        .get(external.path.as_str())
                        .map(|hash| (*hash).into()),
                }
            });
        }
        let text = &self.texts[file];
        let (bl, bc) = text.position(range.0)?;
        let (el, ec) = text.position(range.1)?;
        Ok(EdgeRow {
            source_ref: Some(source.into()),
            target_ref: resolved.map(str::to_owned),
            external_target_fqn: external.map(|t| t.name.clone()),
            external_target_symbol: external.map(|t| {
                key(
                    "python-external",
                    &[&self.world, &t.path, &t.start.to_string(), &t.name],
                )
            }),
            external_target_language: external.map(|_| "python".into()),
            external_target_provider_id: external.map(|_| PRODUCER.into()),
            relation: Some(relation.into()),
            mechanism: Some("pyrefly".into()),
            language: Some("python".into()),
            provider_id: Some(PRODUCER.into()),
            call_kind: Some("DIRECT".into()),
            confidence: Some(
                if unresolved {
                    "UNRESOLVED"
                } else if possible {
                    "INFERRED"
                } else {
                    "EXTRACTED"
                }
                .into(),
            ),
            resolution: Some(
                if unresolved {
                    "unresolved"
                } else if possible {
                    "possible"
                } else {
                    "exact"
                }
                .into(),
            ),
            is_external: Some(i64::from(resolved.is_none())),
            source_file: Some(file.into()),
            source_location: Some(format!("{file}:{bl}:{bc}:{el}:{ec}")),
            begin_line: Some(i64::from(bl)),
            begin_column: Some(i64::from(bc)),
            end_line: Some(i64::from(el)),
            end_column: Some(i64::from(ec)),
            source_ordinal: Some(0),
            syntax_target: Some(syntax.into()),
            metadata: Some(metadata.to_string()),
            source_module: Some(self.input.module(file)),
            source_scope: Some(self.input.context.scope.clone()),
            source_is_key: Some(1),
            target_is_key: Some(1),
            resolved_source: Some(source.into()),
            resolved_target: resolved.map(str::to_owned),
            producer_id: Some(PRODUCER.into()),
            ..Default::default()
        }
        .into_row(&self.world))
    }
}

pub fn emit(
    analyses: &[WorldAnalysis],
    manifest: &Manifest,
    profile: &str,
    push: impl FnMut(Row) -> Result<()>,
) -> Result<()> {
    emit_with_context(
        analyses,
        manifest,
        profile,
        &AnalysisContext::new(Default::default(), None)?,
        push,
    )
}

pub fn emit_with_context(
    analyses: &[WorldAnalysis],
    manifest: &Manifest,
    profile: &str,
    budget: &AnalysisContext,
    mut push: impl FnMut(Row) -> Result<()>,
) -> Result<()> {
    for input in analyses {
        reserve_world(input, manifest, budget)?;
        let world = input.world.clone();
        if !input.context.gaps.is_empty() {
            push(coverage(
                input,
                "*",
                &input.context.gaps.iter().cloned().collect(),
            )?)?;
        }
        let published = manifest
            .files
            .iter()
            .filter(|s| s.language == "python" && s.world == world && !s.auxiliary)
            .map(|s| s.path.as_str())
            .collect::<BTreeSet<_>>();
        let declarations = input
            .analysis
            .declarations
            .iter()
            .filter(|d| published.contains(d.path.as_str()))
            .map(|d| {
                (
                    (
                        d.path.as_str(),
                        if d.kind == "module" {
                            u32::MAX
                        } else {
                            d.start
                        },
                        if d.kind == "source_region" {
                            &d.name
                        } else {
                            ""
                        },
                    ),
                    (d, id(&world, d)),
                )
            })
            .collect();
        let rows = Rows {
            input,
            world: world.clone(),
            declarations,
            hashes: manifest
                .files
                .iter()
                .filter(|s| s.world == world)
                .map(|s| (s.path.as_str(), s.hash.as_str()))
                .collect(),
            texts: input
                .modules
                .iter()
                .map(|m| Ok((m.path.as_str(), SourceText::new(m.source.as_str(), budget)?)))
                .collect::<Result<_>>()?,
        };
        emit_comments(&rows, manifest, budget, &mut push)?;
        emit_declarations(&rows, &mut push)?;
        let gaps = emit_relations(&rows, &published, &mut push)?;
        emit_diagnostics(&rows, manifest, &published, gaps, &mut push)?;
    }
    push(
        ProviderRow {
            provider_id: Some(PRODUCER.into()),
            language: Some("python".into()),
            provider_version: Some(format!(
                "{}-{}",
                codeana_model::python::ADAPTER_VERSION,
                crate::BACKEND_COMMIT
            )),
            operations: Some("[\"declarations\",\"references\",\"calls\",\"comments\"]".into()),
            limitations: Some(
                "[\"static binding only\",\"dynamic and synthesized targets may be unknown\"]"
                    .into(),
            ),
            profile_hash: Some(profile.into()),
        }
        .into_row(""),
    )?;
    Ok(())
}

#[derive(Serialize)]
struct ExtractionSample<'a> {
    source: &'a str,
    byte_start: u32,
    byte_end: u32,
    syntax: Option<&'a str>,
    backend_targets: &'a [Target],
    backend_target_count: usize,
}

fn extraction_sample<'a>(
    source: &'a str,
    byte_start: u32,
    byte_end: u32,
    syntax: Option<&'a str>,
    targets: &'a [Target],
) -> ExtractionSample<'a> {
    ExtractionSample {
        source,
        byte_start,
        byte_end,
        syntax,
        backend_targets: &targets[..targets.len().min(8)],
        backend_target_count: targets.len(),
    }
}

fn semantic_error(code: &str) -> bool {
    matches!(code, "parse-error" | "missing-import" | "missing-source")
}

fn coverage(input: &WorldAnalysis, source: &str, gaps: &BTreeSet<String>) -> Result<Row> {
    let counts = gaps.iter().map(|g| (g, 1)).collect::<BTreeMap<_, _>>();
    Ok(CoverageRow {
        source_file: Some(source.into()),
        module: Some(input.module(source)),
        scope: Some(input.context.scope.clone()),
        language: Some("python".into()),
        provider_id: Some(PRODUCER.into()),
        capability: Some("AGGREGATE".into()),
        status: Some(
            if gaps.is_empty() {
                "complete"
            } else {
                "partial"
            }
            .into(),
        ),
        occurrences: Some(gaps.len().try_into()?),
        groups_count: Some(gaps.len().try_into()?),
        codes: Some(serde_json::to_string(gaps)?),
        code_counts: Some(serde_json::to_string(&counts)?),
        details_truncated: Some(0),
    }
    .into_row(&input.world))
}

fn emit_comments(
    rows: &Rows<'_>,
    manifest: &Manifest,
    budget: &AnalysisContext,
    push: &mut impl FnMut(Row) -> Result<()>,
) -> Result<()> {
    use codeana_model::{CommentBasis, CommentFact, CommentKind, CommentLink, CommentRange};
    for observation in &rows.input.analysis.comments {
        budget.charge(manifest.files.len() as u64, 0, 0)?;
        let Some(source) = manifest.files.iter().find(|s| {
            s.path == observation.path
                && s.world == rows.world
                && s.language == "python"
                && !s.auxiliary
        }) else {
            continue;
        };
        budget.charge(
            1,
            1,
            codeana_model::retained_size(observation)?
                .saturating_mul(8)
                .saturating_add(4096),
        )?;
        let text = &rows.texts[observation.path.as_str()];
        let range = |start: u32, end: u32| -> Result<CommentRange> {
            let (begin_line, begin_column) = text.position(start)?;
            let (end_line, end_column) = text.position(end)?;
            Ok(CommentRange {
                byte_start: start.into(),
                byte_end: end.into(),
                begin_line,
                begin_column,
                end_line,
                end_column,
            })
        };
        let mut fact = CommentFact {
            id: Default::default(),
            source_file: source.path.clone(),
            source_hash: source.hash.clone(),
            module: source.module.clone(),
            scope: source.scope.clone(),
            world: rows.world.clone().into(),
            language: "python".into(),
            provider: PRODUCER.into(),
            producer: PRODUCER.into(),
            kind: if observation.docstring {
                CommentKind::Docstring
            } else {
                CommentKind::Line
            },
            range: range(observation.start, observation.end)?,
            body: observation.body.clone(),
            body_map: observation.body_map.clone(),
            rule_version: "python-comments-v2".into(),
        };
        fact.id = fact.expected_id();
        push(CommentRow::try_from(&fact)?.into_row(&rows.world))?;
        for evidence in &observation.links {
            budget.charge(1, 1, 4096)?;
            let declaration = evidence
                .declaration
                .and_then(|anchor| {
                    rows.declarations
                        .get(&(observation.path.as_str(), anchor, ""))
                })
                .map(|(_, id)| id.clone().into());
            let link = CommentLink {
                comment: fact.id.clone(),
                relation: evidence.relation,
                declaration,
                range: range(evidence.start, evidence.end)?,
                basis: CommentBasis::LanguageRule,
                rule_version: "python-comments-v2".into(),
            };
            push(CommentLinkRow::from_fact(&fact, &link)?.into_row(&rows.world))?;
        }
    }
    for (source, gaps) in &rows.input.analysis.comment_gaps {
        budget.charge(
            manifest.files.len() as u64,
            1,
            8192 + gaps.iter().map(|s| s.len() as u64 * 16).sum::<u64>(),
        )?;
        if !manifest.files.iter().any(|s| {
            &s.path == source && s.world == rows.world && s.language == "python" && !s.auxiliary
        }) {
            continue;
        }
        let counts = gaps.iter().map(|s| (s, 1)).collect::<BTreeMap<_, _>>();
        push(
            CoverageRow {
                source_file: Some(source.clone()),
                module: Some(rows.input.module(source)),
                scope: Some(rows.input.context.scope.clone()),
                language: Some("python".into()),
                provider_id: Some(PRODUCER.into()),
                capability: Some("COMMENTS".into()),
                status: Some(
                    if gaps.is_empty() {
                        "complete"
                    } else {
                        "partial"
                    }
                    .into(),
                ),
                occurrences: Some(gaps.len().try_into()?),
                groups_count: Some(gaps.len().try_into()?),
                codes: Some(serde_json::to_string(gaps)?),
                code_counts: Some(serde_json::to_string(&counts)?),
                details_truncated: Some(0),
            }
            .into_row(&rows.world),
        )?;
    }
    Ok(())
}

fn reserve_world(
    input: &WorldAnalysis,
    manifest: &Manifest,
    budget: &AnalysisContext,
) -> Result<()> {
    budget.charge(1, 1, 512)?;
    // Reserve lookup tables; each source position index accounts for its checkpoints.
    for module in &input.modules {
        budget.charge(1, 1, (module.path.len() as u64).saturating_add(256))?;
    }
    budget.charge(
        manifest.files.len() as u64,
        manifest.files.len() as u64,
        (manifest.files.len() as u64).saturating_mul(128),
    )?;
    for d in &input.analysis.declarations {
        budget.charge(
            1,
            1,
            (d.path.len() + d.qualified_name.len() + d.name.len() + 1024) as u64,
        )?;
    }
    // Each relation may project to several graph rows and metadata strings.
    for c in &input.analysis.calls {
        budget.charge(1, 1, (c.path.len() + c.syntax.len() + 2048) as u64)?;
        for t in &c.targets {
            budget.charge(
                1,
                1,
                ((t.name.len() + t.path.len()) as u64)
                    .saturating_mul(4)
                    .saturating_add(2048),
            )?;
        }
    }
    for r in &input.analysis.references {
        budget.charge(1, 1, (r.path.len() + 2048) as u64)?;
        for t in &r.targets {
            budget.charge(
                1,
                1,
                ((t.name.len() + t.path.len()) as u64)
                    .saturating_mul(4)
                    .saturating_add(2048),
            )?;
        }
    }
    for d in &input.analysis.diagnostics {
        budget.charge(
            1,
            1,
            ((d.path.len() + d.message.len()) as u64)
                .saturating_mul(2)
                .saturating_add(1024),
        )?;
    }
    let declarations = input.analysis.declarations.len() as u64;
    let relations =
        (input.analysis.calls.len() as u64).saturating_add(input.analysis.references.len() as u64);
    let files = input.modules.len() as u64;
    // Owner lookup and per-source coverage scan these collections repeatedly.
    // Reserve their worst-case work, including items excluded by filters.
    budget.charge(
        declarations
            .saturating_mul(declarations)
            .saturating_add(relations.saturating_mul(declarations))
            .saturating_add(
                files.saturating_mul(
                    relations.saturating_add(input.analysis.diagnostics.len() as u64),
                ),
            ),
        0,
        0,
    )?;
    Ok(())
}

fn emit_declarations(rows: &Rows<'_>, push: &mut impl FnMut(Row) -> Result<()>) -> Result<()> {
    let input = rows.input;
    let world = rows.world.as_str();
    for (declaration, id) in rows.declarations.values() {
        let d = declaration;
        let (bl, bc) = rows.texts[d.path.as_str()].position(d.start)?;
        let (el, ec) = rows.texts[d.path.as_str()].position(d.end)?;
        let location = format!("{}:{bl}:{bc}:{el}:{ec}", d.path);
        let kind = d.kind.to_uppercase();
        let region = d.kind == "source_region";
        let lexical = if d.kind == "module" {
            None
        } else {
            rows.declarations
                .range(
                    (declaration.path.as_str(), 0, "")..=(declaration.path.as_str(), u32::MAX, ""),
                )
                .map(|(_, value)| value)
                .filter(|(p, _)| {
                    p.kind == "module"
                        || (matches!(p.kind.as_str(), "class" | "function" | "source_region")
                            && (p.body_start < declaration.body_start
                                || p.body_end > declaration.body_end)
                            && p.body_start <= declaration.body_start
                            && p.body_end >= declaration.body_end)
                })
                .min_by_key(|(p, _)| (p.kind == "module", p.body_end - p.body_start))
        };
        let member = lexical.filter(|(parent, _)| parent.kind == "class" && !region);
        let (dl, dc) = rows.texts[d.path.as_str()].position(d.body_start)?;
        let (zl, zc) = rows.texts[d.path.as_str()].position(d.body_end)?;
        push(
            NodeRow {
                id: Some(id.clone()),
                symbol_id: Some(id.clone()),
                domain: Some("language".into()),
                language: Some("python".into()),
                provider_id: Some(PRODUCER.into()),
                entity_kind: Some("declaration".into()),
                language_kind: Some(kind.clone()),
                label: Some(d.name.clone()),
                kind: Some(kind.clone()),
                qualified_name: Some(d.qualified_name.clone()),
                source_file: Some(d.path.clone()),
                source_location: Some(location.clone()),
                begin_line: Some(i64::from(bl)),
                begin_column: Some(i64::from(bc)),
                end_line: Some(i64::from(el)),
                end_column: Some(i64::from(ec)),
                source_ordinal: Some(0),
                module: Some(input.module(&d.path)),
                scope: Some(input.context.scope.clone()),
                metadata: Some("{}".into()),
                producer_id: Some(PRODUCER.into()),
                ..Default::default()
            }
            .into_row(world),
        )?;
        push(
            DeclarationRow {
                symbol_id: Some(id.clone()),
                domain: Some("language".into()),
                language: Some("python".into()),
                provider_id: Some(PRODUCER.into()),
                entity_kind: Some("declaration".into()),
                language_kind: Some(kind.clone()),
                qualified_name: Some(d.qualified_name.clone()),
                label: Some(d.name.clone()),
                kind: Some(kind.clone()),
                declaration_kind: Some(d.kind.clone()),
                visibility: Some("public".into()),
                modifiers: Some("[]".into()),
                declared_modifiers: Some("[]".into()),
                implicit_modifiers: Some("[]".into()),
                source_file: Some(d.path.clone()),
                source_location: Some(format!("{}:{dl}:{dc}:{zl}:{zc}", d.path)),
                begin_line: Some(dl.into()),
                begin_column: Some(dc.into()),
                end_line: Some(zl.into()),
                end_column: Some(zc.into()),
                module: Some(input.module(&d.path)),
                scope: Some(input.context.scope.clone()),
                nesting_depth: Some(0),
                declaring_type: member.map(|(_, id)| id.clone()),
                direct_member: Some(i64::from(member.is_some())),
                synthetic: Some(i64::from(region)),
                binding_resolved: Some(1),
                producer_id: Some(PRODUCER.into()),
                ..Default::default()
            }
            .into_row(world),
        )?;
        if let Some((_, parent)) = lexical {
            let child = id;
            push(
                EdgeRow {
                    source_ref: Some(parent.clone()),
                    target_ref: Some(child.clone()),
                    resolved_source: Some(parent.clone()),
                    resolved_target: Some(child.clone()),
                    source_is_key: Some(1),
                    target_is_key: Some(1),
                    relation: Some("CONTAINS".into()),
                    is_external: Some(0),
                    language: Some("python".into()),
                    provider_id: Some(PRODUCER.into()),
                    producer_id: Some(PRODUCER.into()),
                    source_file: Some(declaration.path.clone()),
                    source_module: Some(input.module(&declaration.path)),
                    source_scope: Some(input.context.scope.clone()),
                    resolution: Some("exact".into()),
                    confidence: Some("EXTRACTED".into()),
                    ..Default::default()
                }
                .into_row(world),
            )?;
        }
    }
    Ok(())
}

type SourceGaps<'a> = BTreeMap<&'a str, BTreeSet<String>>;

fn emit_relations<'a>(
    rows: &Rows<'a>,
    published: &BTreeSet<&str>,
    push: &mut impl FnMut(Row) -> Result<()>,
) -> Result<SourceGaps<'a>> {
    let input = rows.input;
    let world = rows.world.as_str();
    let mut gaps = BTreeMap::<&str, BTreeSet<String>>::new();
    let mut samples = BTreeMap::<&str, Vec<ExtractionSample<'_>>>::new();
    for call in input
        .analysis
        .calls
        .iter()
        .filter(|c| published.contains(c.path.as_str()))
    {
        let (_, source) = rows
            .owner(&call.path, call.start, call.end)
            .ok_or_else(|| anyhow::anyhow!("PYTHON_CALL_OWNER_MISSING"))?;
        for reason in &call.unknown_reasons {
            gaps.entry(&call.path).or_default().insert(reason.clone());
            let group = samples.entry(reason).or_default();
            if group.len() < 3 {
                group.push(extraction_sample(
                    &call.path,
                    call.start,
                    call.end,
                    Some(&call.syntax),
                    &call.targets,
                ));
            }
        }
        if call.targets.is_empty() {
            push(rows.edge(
                (source, &call.path, (call.start, call.end)),
                "CALLS",
                Endpoint::Unknown,
                &call.syntax,
                false,
                &call.unknown_reasons,
            )?)?;
        } else {
            for target in &call.targets {
                push(rows.edge(
                    (source, &call.path, (call.start, call.end)),
                    "CALLS",
                    rows.endpoint(target),
                    &call.syntax,
                    call.targets.len() > 1 || !call.unknown_reasons.is_empty(),
                    &call.unknown_reasons,
                )?)?;
            }
        }
    }
    for reference in input
        .analysis
        .references
        .iter()
        .filter(|r| published.contains(r.path.as_str()))
    {
        let owner = rows.owner(&reference.path, reference.start, reference.end);
        let mut gap = reference
            .targets
            .is_empty()
            .then_some("reference_target_unknown");
        for target in &reference.targets {
            let endpoint = rows.endpoint(target);
            if matches!(endpoint, Endpoint::MissingInternal) {
                gap = Some("reference_target_not_extracted");
                continue;
            }
            if let Some((_, source)) = owner {
                push(rows.edge(
                    (source, &reference.path, (reference.start, reference.end)),
                    &reference.relation,
                    endpoint,
                    &target.name,
                    reference.targets.len() > 1,
                    &[],
                )?)?;
            }
        }
        if let Some(reason) = gap {
            gaps.entry(&reference.path)
                .or_default()
                .insert(reason.into());
            let group = samples.entry(reason).or_default();
            if group.len() < 3 {
                group.push(extraction_sample(
                    &reference.path,
                    reference.start,
                    reference.end,
                    None,
                    &reference.targets,
                ));
            }
        }
    }
    push(
        ProjectMetaRow {
            key: Some(format!("python.extraction_samples.{world}")),
            value: Some(serde_json::to_string(&samples)?),
        }
        .into_row(world),
    )?;
    Ok(gaps)
}

fn emit_diagnostics<'a>(
    rows: &Rows<'a>,
    manifest: &Manifest,
    published: &BTreeSet<&str>,
    mut gaps: SourceGaps<'a>,
    push: &mut impl FnMut(Row) -> Result<()>,
) -> Result<()> {
    let input = rows.input;
    let world = rows.world.as_str();
    let mut context_gaps = BTreeSet::new();
    for diagnostic in &input.analysis.diagnostics {
        if semantic_error(&diagnostic.code) {
            if diagnostic.attribution == Attribution::Unknown {
                context_gaps.insert("dependency_impact_unknown".into());
            }
            if published.contains(diagnostic.path.as_str()) {
                gaps.entry(&diagnostic.path)
                    .or_default()
                    .insert(diagnostic.code.clone());
            }
            for consumer in &diagnostic.affected_sources {
                if consumer != &diagnostic.path && published.contains(consumer.as_str()) {
                    gaps.entry(consumer)
                        .or_default()
                        .insert(format!("dependency_{}", diagnostic.code));
                }
            }
        }
        let diagnostic_id = key(
            "python-diagnostic",
            &[
                world,
                &diagnostic.path,
                &diagnostic.start.to_string(),
                &diagnostic.end.to_string(),
                &diagnostic.code,
                &diagnostic.message,
            ],
        );
        let origin = if published.contains(diagnostic.path.as_str()) {
            "source"
        } else if manifest
            .files
            .iter()
            .any(|f| f.path == diagnostic.path && f.world == world)
        {
            "auxiliary"
        } else {
            "backend"
        };
        push(DiagnosticRow {
                severity: Some("warning".into()), code: Some(diagnostic.code.clone()),
                phase: Some("analyze".into()), source_file: (origin != "backend").then(|| diagnostic.path.clone()),
                module: Some(input.module(&diagnostic.path)), scope: Some(input.context.scope.clone()),
                language: Some("python".into()), provider_id: Some(PRODUCER.into()),
                reason_code: Some(diagnostic.code.clone()), occurrence_count: Some(1),
                sample: Some(diagnostic.message.clone()),
                sample_details: Some(json!({"diagnostic_id":diagnostic_id,"origin":origin,"source":diagnostic.path,
                    "byte_start":diagnostic.start,"byte_end":diagnostic.end,
                    "attribution":diagnostic.attribution,"affected_sources":diagnostic.affected_sources}).to_string()),
                ..Default::default()
            }.into_row(world))?;
    }
    if !context_gaps.is_empty() {
        push(coverage(input, "*", &context_gaps)?)?;
    }
    for file in published {
        let gaps = gaps.remove(*file).unwrap_or_default();
        push(coverage(input, file, &gaps)?)?;
    }
    Ok(())
}
