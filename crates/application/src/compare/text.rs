//! Compact comparison projection. Records carry one rendered row across the query stream.
use super::{Endpoint, FileRecord, Summary, Verified, binding, source};
use crate::presentation::{fenced_body, position, scalar, value_text};
use anyhow::{Result, bail};
use codeana_model::{Record, compare::Anchor};
use serde::{Deserialize, Serialize};
use std::fmt::Write;

#[derive(Deserialize, Serialize)]
struct Row<'a> {
    text: &'a str,
    evidence_omitted: bool,
}

fn row(text: &str, evidence_omitted: bool) -> Result<Record> {
    Ok(Record::display(&Row {
        text,
        evidence_omitted,
    })?)
}

pub(crate) fn append(rows: &[Record], out: &mut String) -> Result<()> {
    let projected = rows
        .iter()
        .map(|record| {
            let Record::Display(record) = record else {
                bail!("invalid compact comparison record");
            };
            Ok(Row::deserialize(record.value())?)
        })
        .collect::<Result<Vec<_>>>()?;
    if let Some((summary, files)) = projected.split_first() {
        out.push_str(summary.text);
        let omitted = files.iter().filter(|row| row.evidence_omitted).count();
        if omitted > 0 {
            writeln!(out, "file-evidence-omitted: {omitted}")?;
        }
        for file in files {
            out.push_str(file.text);
        }
    }
    Ok(())
}

fn endpoint(side: Endpoint) -> &'static str {
    match side {
        Endpoint::Before => "before",
        Endpoint::After => "after",
    }
}

pub(super) fn summary(summary: &Summary<'_>, prefix: &str, verification: bool) -> Result<Record> {
    let mut out = String::new();
    writeln!(
        out,
        "before: {}\nafter: {}",
        summary.commits.before, summary.commits.after
    )?;
    writeln!(out, "files: {}", summary.file_count)?;
    if !verification {
        writeln!(
            out,
            "git-root: {}",
            scalar(&summary.git_root.to_string_lossy())
        )?;
        if !prefix.is_empty() {
            writeln!(out, "git-prefix: {}", scalar(prefix))?;
        }
        writeln!(
            out,
            "patch-argv: {} BEFORE AFTER --",
            source::PATCH_PREFIX.join(" ")
        )?;
    }
    let graph = summary.graph;
    write!(out, "graph: {}", graph.state)?;
    for side in &graph.matched_endpoints {
        write!(out, " {}", endpoint(*side))?;
    }
    if let Some(reason) = &graph.reason {
        write!(out, " {}", scalar(reason))?;
    }
    out.push('\n');
    if let Some(revision) = &graph.revision {
        writeln!(out, "revision: {}", scalar(revision))?;
    }
    if let Some(profile) = &graph.profile {
        writeln!(out, "profile: {}", scalar(profile))?;
    }
    row(&out, false)
}

pub(super) fn file(record: &FileRecord<'_>, omitted: &[&str]) -> Result<Record> {
    let file = record.file;
    let mut out = String::new();
    write!(out, "{} ", file.status)?;
    if let Some(score) = file.similarity {
        write!(out, "{score}% ")?;
    }
    match (&file.before_path, &file.after_path) {
        (Some(before), Some(after)) if before != after => {
            write!(out, "{} -> {}", scalar(before), scalar(after))?;
        }
        (Some(path), _) | (_, Some(path)) => out.push_str(&scalar(path)),
        _ => bail!("comparison file has no path"),
    }
    if file.before_mode != file.after_mode {
        write!(out, " [mode {} -> {}]", file.before_mode, file.after_mode)?;
    } else if file.before_mode != "100644" {
        write!(out, " [mode {}]", file.before_mode)?;
    }
    out.push('\n');
    let mut limited = false;
    if let Some(delta) = &record.declarations {
        let delta = serde_json::to_value(delta)?;
        let state = delta.get("state").and_then(serde_json::Value::as_str);
        limited = matches!(state, Some("limited" | "syntax_unavailable"));
        if delta.get("changes").is_some() {
            writeln!(out, "  declarations")?;
            value_text(&mut out, &delta, 4);
        } else if let Some(state) = state {
            writeln!(out, "  syntax: {state}")?;
        }
    }
    if let Some(current) = &record.current {
        limited |= current.limited;
        writeln!(
            out,
            "  graph: {} ({} sampled relations{})",
            current.state,
            current.relations.len(),
            if current.limited { ", limited" } else { "" }
        )?;
        let mut world = None;
        for relation in &current.relations {
            if world != Some(relation.world.as_str()) {
                world = Some(relation.world.as_str());
                writeln!(out, "    world: {}", scalar(&relation.world))?;
            }
            writeln!(
                out,
                "      {} {} {} {}{} -> {}",
                relation.direction,
                scalar(&relation.relation),
                scalar(&relation.status),
                scalar(&relation.path),
                position(relation.range.as_ref()),
                scalar(&relation.target)
            )?;
        }
        if let Some(candidate) = &current.verify_candidate {
            writeln!(out, "  verify-candidate: {}", candidate.kind.as_str())?;
            for (side, at) in [("before", &candidate.before), ("after", &candidate.after)] {
                if let Some(at) = at {
                    anchor(&mut out, "    ", side, at)?;
                }
            }
        }
    }
    if let Some(limit) = record.evidence_limit {
        writeln!(out, "  evidence-limit: {limit}")?;
    }
    if !omitted.is_empty() {
        writeln!(
            out,
            "  evidence-omitted: {} (response_byte_limit)",
            omitted.join(", ")
        )?;
    }
    if let Some(patch) = &record.patch {
        writeln!(out, "  patch:")?;
        fenced_body(&mut out, "diff", patch);
    } else if record.patch_state == Some("use_git_diff") {
        writeln!(out, "  patch: use patch-argv")?;
    }
    let unavailable = record.evidence_limit.is_some() || record.patch_state == Some("use_git_diff");
    row(&out, limited || unavailable || !omitted.is_empty())
}

fn anchor(out: &mut String, indent: &str, side: &str, at: &Anchor) -> Result<()> {
    write!(
        out,
        "{indent}{side}: {} @{}:{}",
        scalar(&at.path),
        at.line,
        at.column
    )?;
    if !at.world.is_empty() {
        write!(out, " world {}", scalar(&at.world))?;
    }
    if !at.module.is_empty() {
        write!(out, " module {}", scalar(&at.module))?;
    }
    out.push('\n');
    Ok(())
}

fn check(out: &mut String, side: &str, check: &binding::Check) -> Result<()> {
    write!(out, "{side}-binding: {}", check.state)?;
    if let Some(reason) = &check.reason {
        write!(out, " {}", scalar(reason))?;
    }
    out.push('\n');
    if let Some(at) = &check.anchor {
        anchor(out, "  ", "anchor", at)?;
    }
    if let Some(basis) = &check.basis {
        writeln!(out, "  basis: {}", basis.source)?;
        writeln!(out, "  profile: {}", scalar(&basis.profile))?;
        writeln!(out, "  world: {}", scalar(&basis.world))?;
        writeln!(out, "  module: {}", scalar(&basis.module))?;
        if let Some(revision) = &basis.revision {
            writeln!(out, "  revision: {}", scalar(revision))?;
        }
    }
    for target in &check.targets {
        write!(out, "  target: {}", scalar(&target.id))?;
        if let Some(artifact) = &target.artifact {
            write!(out, " artifact {}", scalar(artifact))?;
        }
        out.push('\n');
    }
    Ok(())
}

pub(super) fn verification(result: &Verified) -> Result<Record> {
    let mut out = String::new();
    writeln!(
        out,
        "verification: {} {}",
        result.relation.as_str(),
        result.outcome
    )?;
    writeln!(out, "correspondence: {}", result.correspondence)?;
    check(&mut out, "before", &result.before)?;
    check(&mut out, "after", &result.after)?;
    row(&out, false)
}
