//! Translate Rust facts into the shared typed graph archive contract.
use crate::{Analysis, incremental};
use anyhow::Result;
use codeana_contracts::{
    graph::Row,
    graph_rows::{
        AnalysisDependencyRow, CommentLinkRow, CommentRow, CoverageRow, DeclarationRow,
        DiagnosticRow, EdgeRow, GraphRow, NodeRow, ProjectMetaRow, ProviderRow, SourceStateRow,
    },
};
use codeana_graph_io::archive::{Builder, GraphArchive};
use codeana_model::{
    AnalysisContext, DomainError, SourcePositions,
    rust::{AnalysisConfig, PRODUCER, SourceState},
    source_positions::SourceLineBreaks,
};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

/// Clamp offsets from rust-analyzer to the original UTF-8 source.
struct LineIndex<'a> {
    text: &'a str,
    positions: SourcePositions,
    budget: Option<&'a AnalysisContext>,
}

impl<'a> LineIndex<'a> {
    fn new(text: &'a str, budget: Option<&'a AnalysisContext>) -> Result<Self> {
        let positions = SourcePositions::new(text, SourceLineBreaks::Standard, &|work, bytes| {
            Self::admit(budget, work, bytes)
        })?;
        Ok(Self {
            text,
            positions,
            budget,
        })
    }

    fn position(&self, offset: usize) -> Result<(i64, i64)> {
        let mut end = offset.min(self.text.len());
        while !self.text.is_char_boundary(end) {
            end -= 1;
        }
        let (line, column) = self.positions.position(self.text, end, &|work, bytes| {
            Self::admit(self.budget, work, bytes)
        })?;
        Ok((line.into(), column.into()))
    }

    fn admit(budget: Option<&AnalysisContext>, work: u64, bytes: u64) -> Result<(), DomainError> {
        if let Some(budget) = budget {
            budget
                .charge(work, 0, bytes)
                .map_err(DomainError::analysis)?;
        }
        Ok(())
    }
}

pub struct Prepared {
    pub replacements: BTreeSet<(String, String)>,
    pub states: Vec<SourceState>,
}
pub fn prepare(
    config: &AnalysisConfig,
    analysis: &Analysis,
    baseline: Option<&[SourceState]>,
) -> Prepared {
    prepare_with_context(config, analysis, baseline, None)
        .expect("unmetered record preparation is infallible")
}
pub fn prepare_with_context(
    config: &AnalysisConfig,
    analysis: &Analysis,
    baseline: Option<&[SourceState]>,
    budget: Option<&codeana_model::AnalysisContext>,
) -> Result<Prepared> {
    let states = incremental::states_with_context(config, analysis, budget)?;
    let replacements = if let Some(old) = baseline {
        incremental::dirty_with_context(old, &states, budget)?
    } else {
        let mut replacements = BTreeSet::new();
        for state in &states {
            if let Some(budget) = budget {
                budget.charge(1, 0, (state.file.len() + state.world.len()) as u64 + 128)?;
            }
            replacements.insert((state.file.clone(), state.world.clone()));
        }
        replacements
    };
    Ok(Prepared {
        states,
        replacements,
    })
}

pub struct Records {
    pub archive: GraphArchive,
    pub replacements: BTreeSet<(String, String)>,
    pub states: Vec<SourceState>,
}
pub fn records(
    config: &AnalysisConfig,
    analysis: &Analysis,
    baseline: Option<&[SourceState]>,
) -> Result<Records> {
    let prepared = prepare(config, analysis, baseline);
    let mut out = Builder::new(Some(&config.scratch), u64::MAX, u64::MAX)?;
    emit(config, analysis, &prepared, |row| out.push(&row))?;
    Ok(Records {
        archive: out.seal()?,
        replacements: prepared.replacements,
        states: prepared.states,
    })
}
/// Stream rows to a bounded sink; archive and IPC share the same fact generation.
pub fn emit(
    config: &AnalysisConfig,
    analysis: &Analysis,
    prepared: &Prepared,
    push: impl FnMut(Row) -> Result<()>,
) -> Result<()> {
    emit_with_context(config, analysis, prepared, None, push)
}

pub fn emit_with_context(
    config: &AnalysisConfig,
    analysis: &Analysis,
    prepared: &Prepared,
    budget: Option<&codeana_model::AnalysisContext>,
    mut push: impl FnMut(Row) -> Result<()>,
) -> Result<()> {
    let charge = |work, bytes| -> Result<()> {
        if let Some(budget) = budget {
            budget.charge(work, 0, bytes)?;
        }
        Ok(())
    };
    // Reserve lookup storage before collecting; the position index accounts for its checkpoints.
    let lookups = (analysis.texts.len() + analysis.declarations.len()) as u64;
    charge(lookups, lookups.saturating_mul(128))?;
    let states = &prepared.states;
    let replacements: BTreeSet<_> = prepared
        .replacements
        .iter()
        .map(|(path, world)| (path.as_str(), world.as_str()))
        .collect();
    let wanted = |file: &str, world: &str| replacements.contains(&(file, world));
    let lines = analysis
        .texts
        .iter()
        .map(|(path, text)| Ok((path.as_str(), LineIndex::new(text, budget)?)))
        .collect::<Result<BTreeMap<_, _>>>()?;
    let declarations = analysis
        .declarations
        .iter()
        .map(|d| (d.id.as_str(), d))
        .collect::<BTreeMap<_, _>>();
    for d in &analysis.declarations {
        let bytes = [
            &d.id,
            &d.name,
            &d.qualified_name,
            &d.source,
            &d.world,
            &d.module,
            &d.scope,
            &d.signature_hash,
        ]
        .iter()
        .fold(0u64, |n, s| n.saturating_add(s.len() as u64));
        // Multiple schema rows, metadata escaping, IDs, and temporary formatting.
        charge(1, bytes.saturating_mul(96).saturating_add(4096))?;
        if !wanted(&d.source, &d.world) {
            continue;
        }
        let text = &lines[d.source.as_str()];
        let (bl, bc) = text.position(d.start)?;
        let (el, ec) = text.position(d.end)?;
        let location = format!("{}:{bl}:{bc}:{el}:{ec}", d.source);
        let (ns, ne) = d.name_range.unwrap_or((d.start, d.end));
        let (nl, nc) = text.position(ns)?;
        let (zl, zc) = text.position(ne)?;
        let member = d
            .parent
            .as_deref()
            .and_then(|p| declarations.get(p))
            .filter(|p| {
                matches!(
                    p.kind.as_str(),
                    "struct" | "enum" | "union" | "impl" | "trait" | "variant"
                )
            });
        let metadata =
            json!({"rust_kind":d.kind,"signature_hash":d.signature_hash,"generated":d.synthetic})
                .to_string();
        push(
            NodeRow {
                id: Some((d.id).to_string()),
                symbol_id: Some((d.id).to_string()),
                domain: Some(("language").to_string()),
                language: Some(("rust").to_string()),
                provider_id: Some((PRODUCER).to_string()),
                entity_kind: Some(("declaration").to_string()),
                language_kind: Some((d.kind).to_string()),
                label: Some((d.name).to_string()),
                kind: Some((d.kind).to_string()),
                qualified_name: Some((d.qualified_name).to_string()),
                package: None,
                namespace: None,
                source_file: Some((d.source).to_string()),
                source_location: Some(format!("{}:{nl}:{nc}:{zl}:{zc}", d.source)),
                begin_line: Some(nl),
                begin_column: Some(nc),
                end_line: Some(zl),
                end_column: Some(zc),
                source_ordinal: Some(0),
                module: Some((d.module).to_string()),
                scope: Some((d.scope).to_string()),
                metadata: Some((metadata).to_string()),
                arity_key: None,
                producer_id: Some((PRODUCER).to_string()),
            }
            .into_row(&d.world),
        )?;
        push(
            DeclarationRow {
                symbol_id: Some((d.id).to_string()),
                domain: Some(("language").to_string()),
                language: Some(("rust").to_string()),
                provider_id: Some((PRODUCER).to_string()),
                entity_kind: Some(("declaration").to_string()),
                language_kind: Some((d.kind).to_string()),
                qualified_name: Some((d.qualified_name).to_string()),
                label: Some((d.name).to_string()),
                kind: Some((d.kind).to_string()),
                declaration_kind: Some((d.kind).to_string()),
                type_kind: None,
                visibility: Some((d.visibility).to_string()),
                modifiers: Some(("[]").to_string()),
                declared_modifiers: Some(("[]").to_string()),
                implicit_modifiers: Some(("[]").to_string()),
                declaring_type: member.map(|p| p.id.clone()),
                namespace: None,
                source_file: Some((d.source).to_string()),
                source_location: Some((location).to_string()),
                begin_line: Some(bl),
                begin_column: Some(bc),
                end_line: Some(el),
                end_column: Some(ec),
                module: Some((d.module).to_string()),
                scope: Some((d.scope).to_string()),
                nesting_depth: Some(0),
                direct_member: Some(i64::from(member.is_some())),
                synthetic: Some(i64::from(d.synthetic)),
                binding_resolved: Some(i64::from(d.resolved)),
                producer_id: Some((PRODUCER).to_string()),
            }
            .into_row(&d.world),
        )?;
        if let Some(parent) = &d.parent {
            let r = crate::Relation {
                source: parent.clone(),
                target: Some(d.id.clone()),
                external: None,
                external_evidence: None,
                kind: codeana_model::rust::RustRelation::Contains,
                file: d.source.clone(),
                world: d.world.clone(),
                start: d.start,
                end: d.end,
                syntax: String::new(),
                resolution: codeana_model::rust::RustResolution::Exact,
            };
            push(edge(&r, &d.module, &d.scope, text)?)?;
        }
    }
    for r in &analysis.relations {
        let bytes = [&r.source, &r.file, &r.world, &r.syntax]
            .iter()
            .fold(0u64, |n, s| n.saturating_add(s.len() as u64))
            .saturating_add(r.target.as_ref().map_or(0, |s| s.len() as u64))
            .saturating_add(r.external.as_ref().map_or(0, |s| s.len() as u64));
        charge(1, bytes.saturating_mul(48).saturating_add(2048))?;
        if !wanted(&r.file, &r.world)
            || (r.kind != "CALLS" && r.target.is_none() && r.external.is_none())
        {
            continue;
        }
        if let Some(d) = declarations.get(r.source.as_str()) {
            push(edge(r, &d.module, &d.scope, &lines[r.file.as_str()])?)?;
        }
    }
    for ((file, world), gaps) in &analysis.gaps {
        let bytes = gaps.iter().fold((file.len() + world.len()) as u64, |n, g| {
            n.saturating_add(g.len() as u64)
        });
        charge(
            gaps.len() as u64 + 1,
            bytes
                .saturating_mul(48)
                .saturating_add((gaps.len() as u64 + 1).saturating_mul(2048)),
        )?;
        if !wanted(file, world) {
            continue;
        }
        let input = config
            .inputs
            .crates
            .iter()
            .find(|c| &c.world == world)
            .unwrap();
        let counts = gaps.iter().map(|g| (g, 1)).collect::<BTreeMap<_, _>>();
        push(
            CoverageRow {
                source_file: Some((file).to_string()),
                module: Some((input.module).to_string()),
                scope: Some((input.scope).to_string()),
                language: Some(("rust").to_string()),
                provider_id: Some((PRODUCER).to_string()),
                capability: Some(("AGGREGATE").to_string()),
                status: Some(
                    (if gaps.is_empty() {
                        "complete"
                    } else {
                        "partial"
                    })
                    .to_string(),
                ),
                occurrences: Some(i64::try_from(gaps.len())?),
                groups_count: Some(i64::try_from(gaps.len())?),
                codes: Some((serde_json::to_string(gaps)?).to_string()),
                code_counts: Some((serde_json::to_string(&counts)?).to_string()),
                details_truncated: Some(0),
            }
            .into_row(world),
        )?;
        for gap in gaps {
            push(
                DiagnosticRow {
                    severity: Some(("warning").to_string()),
                    code: Some((gap).to_string()),
                    phase: Some(("analyze").to_string()),
                    source_file: Some((file).to_string()),
                    module: Some((input.module).to_string()),
                    scope: Some((input.scope).to_string()),
                    symbol: None,
                    language: Some(("rust").to_string()),
                    provider_id: Some((PRODUCER).to_string()),
                    provider_reason: None,
                    reason_code: Some((gap).to_string()),
                    sample_details: None,
                    occurrence_count: Some(1),
                    sample: Some((gap).to_string()),
                }
                .into_row(world),
            )?;
        }
    }
    for observation in &analysis.comments {
        let fact = &observation.fact;
        if !wanted(&fact.source_file, fact.world.as_str()) {
            continue;
        }
        charge(
            1,
            codeana_model::retained_size(fact)?
                .saturating_mul(8)
                .saturating_add(2048),
        )?;
        push(CommentRow::try_from(fact)?.into_row(fact.world.as_str()))?;
        for link in &observation.links {
            charge(
                1,
                codeana_model::retained_size(link)?
                    .saturating_mul(8)
                    .saturating_add(2048),
            )?;
            push(CommentLinkRow::from_fact(fact, link)?.into_row(fact.world.as_str()))?;
        }
    }
    for ((file, world), gaps) in &analysis.comment_gaps {
        if !wanted(file, world) {
            continue;
        }
        let input = config
            .inputs
            .crates
            .iter()
            .find(|c| &c.world == world)
            .expect("captured comment world");
        charge(
            gaps.len() as u64 + 1,
            8192 + gaps.iter().map(|s| s.len() as u64 * 16).sum::<u64>(),
        )?;
        let counts = gaps.iter().map(|gap| (gap, 1)).collect::<BTreeMap<_, _>>();
        push(
            CoverageRow {
                source_file: Some(file.clone()),
                module: Some(input.module.clone()),
                scope: Some(input.scope.clone()),
                language: Some("rust".into()),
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
            .into_row(world),
        )?;
    }
    for state in states {
        let bytes = codeana_model::retained_size(state)?;
        charge(
            state.dependencies.len() as u64 + 1,
            bytes.saturating_mul(24).saturating_add(2048),
        )?;
        if !wanted(&state.file, &state.world) {
            continue;
        }
        push(
            SourceStateRow {
                source_file: Some((state.file).to_string()),
                world: Some((state.world).to_string()),
                state: Some((serde_json::to_string(state)?).to_string()),
            }
            .into_row(&state.world),
        )?;
        for dep in &state.dependencies {
            push(
                AnalysisDependencyRow {
                    source_file: Some((state.file).to_string()),
                    world: Some((state.world).to_string()),
                    kind: Some(dep.kind.as_str().into()),
                    target_world: Some((dep.world).to_string()),
                    target_key: Some((dep.key).to_string()),
                }
                .into_row(&state.world),
            )?;
        }
    }
    push(
        ProviderRow {
            provider_id: Some((PRODUCER).to_string()),
            language: Some(("rust").to_string()),
            provider_version: Some((crate::ADAPTER_VERSION).to_string()),
            operations: Some(
                ("[\"declarations\",\"references\",\"calls\",\"comments\"]").to_string(),
            ),
            limitations: Some(
                ("[\"no proc-macro execution\",\"dynamic dispatch incomplete\"]").to_string(),
            ),
            profile_hash: Some((codeana_model::digest(&config.inputs)).to_string()),
        }
        .into_row(""),
    )?;
    push(
        ProjectMetaRow {
            key: Some(("rust.analysis_mode").to_string()),
            value: Some((config.mode).to_string()),
        }
        .into_row(""),
    )?;
    Ok(())
}

fn edge(r: &crate::Relation, module: &str, scope: &str, text: &LineIndex<'_>) -> Result<Row> {
    let (bl, bc) = text.position(r.start)?;
    let (el, ec) = text.position(r.end)?;
    Ok(EdgeRow {
        source_ref: Some((r.source).to_string()),
        target_ref: r.target.as_ref().map(|v| v.to_string()),
        external_target_fqn: r.external.as_ref().map(|v| v.to_string()),
        external_target_symbol: None,
        external_target_language: r.external.as_ref().map(|_| "rust").map(str::to_owned),
        external_target_provider_id: r.external.as_ref().map(|_| PRODUCER).map(str::to_owned),
        relation: Some((r.kind).to_string()),
        semantic: None,
        mechanism: Some(("rust-analyzer").to_string()),
        language: Some(("rust").to_string()),
        provider_id: Some((PRODUCER).to_string()),
        call_kind: Some((if r.kind == "CALLS" { "DIRECT" } else { "" }).to_string()),
        confidence: Some(
            (if r.resolution == "exact" {
                "EXTRACTED"
            } else {
                "UNRESOLVED"
            })
            .to_string(),
        ),
        resolution: Some((r.resolution).to_string()),
        context: None,
        is_external: Some(i64::from(r.target.is_none())),
        source_file: Some((r.file).to_string()),
        source_location: Some((format!("{}:{bl}:{bc}:{el}:{ec}", r.file)).to_string()),
        begin_line: Some(bl),
        begin_column: Some(bc),
        end_line: Some(el),
        end_column: Some(ec),
        source_ordinal: Some(0),
        syntax_target: Some((r.syntax).to_string()),
        receiver_static_type: None,
        metadata: Some(r.external_evidence.as_ref().map_or_else(
            || "{}".to_owned(),
            |evidence| json!({"external_target_evidence": evidence}).to_string(),
        )),
        source_module: Some((module).to_string()),
        source_scope: Some((scope).to_string()),
        source_is_key: Some(1),
        target_is_key: Some(1),
        resolved_source: Some((r.source).to_string()),
        resolved_target: r.target.as_ref().map(|v| v.to_string()),
        target_arity_key: None,
        producer_id: Some((PRODUCER).to_string()),
    }
    .into_row(&r.world))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn indexed_positions_preserve_utf16_crlf_and_clamping() {
        for text in ["", "hello\r\n中文😀\nend", "😀"] {
            let lines = LineIndex::new(text, None).unwrap();
            for offset in 0..=text.len() + 2 {
                let mut end = offset.min(text.len());
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                let prefix = &text[..end];
                assert_eq!(
                    lines.position(offset).unwrap(),
                    (
                        prefix.bytes().filter(|b| *b == b'\n').count() as i64 + 1,
                        prefix.rsplit('\n').next().unwrap().encode_utf16().count() as i64 + 1
                    )
                );
            }
        }
    }

    #[test]
    fn position_lookup_respects_bare_cr_and_the_remaining_task_budget() {
        let text = "😀\r\nfirst\r😀x\nend";
        let budget = AnalysisContext::new(Default::default(), None).unwrap();
        let lines = LineIndex::new(text, Some(&budget)).unwrap();
        let before = budget.usage().work;
        assert_eq!(lines.position(text.find('x').unwrap()).unwrap(), (3, 3));
        assert!(budget.usage().work > before);
        budget.cancel();
        assert!(lines.position(text.len()).is_err());
        assert!(LineIndex::new(text, Some(&budget)).is_err());
    }
}
