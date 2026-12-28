//! Page-local text references and shared context.
use super::{
    DispatchCandidate, Map, TracePath, Value, Write, call_sites, external_note, scalar, value_text,
};
use anyhow::Result;
use codeana_model::Fact;
use std::collections::BTreeMap;

pub(super) fn shared_site_fields(fact: &Fact, site: &Value) -> Map<String, Value> {
    let mut fields = Map::new();
    for key in ["context", "ordinal", "origin", "resolution_status"] {
        if let Some(value) = site.get(key) {
            fields.insert(key.into(), value.clone());
        }
    }
    if !fact.relation.is_empty() && site.get("relation").is_none() {
        fields.insert("relation".into(), Value::String(fact.relation.clone()));
    }
    fields
}

fn identity(value: &str) -> String {
    if value.starts_with('@') {
        serde_json::to_string(value).expect("string encoding")
    } else {
        scalar(value)
    }
}

pub(super) fn trace(out: &mut String, path: &TracePath) {
    let mut nodes = BTreeMap::new();
    for (index, node) in path.nodes.iter().enumerate() {
        nodes
            .entry(node.as_str())
            .and_modify(|position| *position = None)
            .or_insert(Some(index + 1));
    }
    let endpoint = |node: &str| match nodes.get(node).copied().flatten() {
        Some(position) => format!("[{position}]"),
        None => identity(node),
    };
    let _ = writeln!(out, "{} → {}", endpoint(&path.from), endpoint(&path.to));
    for (index, node) in path.nodes.iter().enumerate() {
        let _ = writeln!(out, "  {} {}", index + 1, identity(node));
    }
    for hop in &path.hops {
        let _ = writeln!(
            out,
            "  {} {} → {}{}",
            scalar(&hop.kind),
            endpoint(&hop.from),
            endpoint(&hop.to),
            external_note(hop.target_kind, hop.target_origin.as_ref())
        );
        call_sites(out, hop, false, scalar);
    }
}

pub(super) fn same_dispatch(a: &DispatchCandidate, b: &DispatchCandidate) -> bool {
    (&a.call_site, &a.algorithm, &a.analysis_world, &a.world)
        == (&b.call_site, &b.algorithm, &b.analysis_world, &b.world)
}

fn proofs(row: &DispatchCandidate) -> impl Iterator<Item = (&'static str, &str)> {
    row.proof.iter().map(|id| ("proof", id.as_str())).chain(
        row.type_proof
            .iter()
            .flatten()
            .map(|id| ("type-proof", id.as_str())),
    )
}

pub(super) fn dispatch(out: &mut String, rows: &[&DispatchCandidate]) -> Result<()> {
    let first = rows[0];
    writeln!(out, "call: {}", scalar(&first.call_site))?;
    if let Some(algorithm) = &first.algorithm {
        writeln!(out, "  algorithm: {}", scalar(algorithm))?;
    }
    if let Some(world) = &first.analysis_world {
        writeln!(out, "  analysis: {}", scalar(world))?;
    }
    if !first.world.is_empty() {
        writeln!(out, "  world: {}", scalar(&first.world))?;
    }
    let mut counts = BTreeMap::new();
    for (role, id) in rows.iter().flat_map(|row| proofs(row)) {
        *counts.entry((role, id)).or_insert(0usize) += 1;
    }
    let mut references = BTreeMap::new();
    for (role, id) in rows.iter().flat_map(|row| proofs(row)) {
        if counts[&(role, id)] > 1 && !references.contains_key(&(role, id)) {
            let index = references.len() + 1;
            writeln!(out, "  @p{index}: {}", identity(id))?;
            references.insert((role, id), index);
        }
    }
    for row in rows {
        match &row.candidate {
            Some(kind) => writeln!(out, "  candidate: {}", scalar(kind))?,
            None => writeln!(out, "  candidate")?,
        }
        if let Some(origin) = &row.binding_origin {
            writeln!(out, "    binding-origin: {}", scalar(origin))?;
        }
        if let Some(executable) = row.executable {
            writeln!(out, "    executable: {executable}")?;
        }
        if let Some(modeled) = &row.modeled {
            value_text(out, &serde_json::to_value(modeled)?, 4);
        }
        if let Some(binding) = &row.binding {
            writeln!(out, "    binding: {binding}")?;
        }
        if let Some(target) = &row.target {
            let label = if row.possible { "possible" } else { "target" };
            writeln!(out, "    {label}: {}", scalar(target))?;
            for support in &row.wiring {
                writeln!(
                    out,
                    "      injection {} via {}",
                    scalar(&support.injection_point),
                    scalar(&support.wire)
                )?;
                if let Some(bean) = &support.matching_bean {
                    writeln!(out, "      matching bean {}", scalar(bean))?;
                }
            }
        }
        for (role, id) in proofs(row) {
            if let Some(index) = references.get(&(role, id)) {
                writeln!(out, "    {role}: @p{index}")?;
            } else {
                writeln!(out, "    {role}: {}", identity(id))?;
            }
        }
        if row.type_proof.as_ref().is_some_and(Vec::is_empty) {
            writeln!(out, "    type-proof: []")?;
        }
    }
    Ok(())
}

pub(super) fn hit_ranges(hits: &[usize]) -> String {
    let mut output = String::new();
    let mut remaining = hits;
    while let Some((&first, tail)) = remaining.split_first() {
        let mut count = 1;
        let mut last = first;
        for &next in tail {
            if last.checked_add(1) != Some(next) {
                break;
            }
            last = next;
            count += 1;
        }
        if !output.is_empty() {
            output.push(',');
        }
        let _ = write!(output, "{first}");
        if first != last {
            let _ = write!(output, "-{last}");
        }
        remaining = &remaining[count..];
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_keep_proof_roles_duplicates_and_trace_occurrences() -> Result<()> {
        let first = DispatchCandidate {
            proof: vec!["edge:a".into(), "edge:a".into()],
            type_proof: Some(vec!["edge:a".into()]),
            ..Default::default()
        };
        let second = DispatchCandidate {
            type_proof: Some(Vec::new()),
            ..Default::default()
        };
        let mut text = String::new();
        dispatch(&mut text, &[&first, &second])?;
        assert_eq!(text.matches("proof: @p1").count(), 2);
        assert_eq!(text.matches("@p1: edge:a").count(), 1);
        assert!(text.contains("type-proof: edge:a\n  candidate\n    type-proof: []"));
        text.clear();
        let path = TracePath {
            from: "a".into(),
            to: "b".into(),
            nodes: ["a", "a", "b"].map(str::to_owned).to_vec(),
            hops: Vec::new(),
        };
        trace(&mut text, &path);
        assert_eq!(text, "a → [3]\n  1 a\n  2 a\n  3 b\n");
        assert_eq!(hit_ranges(&[1, 2, 3, 5, 5, 6, 8, 9]), "1-3,5,5-6,8-9");
        Ok(())
    }
}
