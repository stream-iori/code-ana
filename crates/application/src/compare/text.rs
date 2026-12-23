//! Render compact comparison rows from typed evidence.
use super::{Endpoint, FileRecord, Summary, Verified, binding, source};
use crate::presentation::{fenced_body, position, scalar};
use anyhow::{Result, bail};
use codeana_model::{
    Record,
    compare::{Anchor, Basis, ComparisonRow, Graph, SyntaxState},
};
use std::fmt::Write;

pub(crate) fn append(rows: &[Record], out: &mut String) -> Result<()> {
    let mut graph = None;
    for row in rows {
        let Record::Compare(record) = row else {
            bail!("invalid comparison record");
        };
        match record.as_ref() {
            ComparisonRow::Comparison(summary) => {
                render_summary(out, summary)?;
                graph = Some(&summary.graph);
                let omitted = rows
                    .iter()
                    .filter(|row| {
                        matches!(row, Record::Compare(item)
                        if matches!(item.as_ref(), ComparisonRow::File(file) if incomplete(file)))
                    })
                    .count();
                if omitted > 0 {
                    writeln!(out, "file-evidence-omitted: {omitted}")?;
                }
            }
            ComparisonRow::File(file) => render_file(out, file)?,
            ComparisonRow::Verification(result) => render_verification(out, result, graph)?,
        }
    }
    Ok(())
}

fn incomplete(file: &FileRecord) -> bool {
    file.evidence_limit.is_some()
        || file.patch_state.as_deref() == Some("use_git_diff")
        || !file.omitted.is_empty()
        || file.current.as_ref().is_some_and(|current| current.limited)
        || matches!(
            file.declarations.as_ref().map(|delta| delta.state),
            Some(SyntaxState::Limited | SyntaxState::SyntaxUnavailable)
        )
}

fn endpoint(side: Endpoint) -> &'static str {
    match side {
        Endpoint::Before => "before",
        Endpoint::After => "after",
    }
}

fn render_summary(out: &mut String, summary: &Summary) -> Result<()> {
    writeln!(
        out,
        "before: {}\nafter: {}",
        summary.commits.before, summary.commits.after
    )?;
    writeln!(out, "files: {}", summary.file_count)?;
    if !summary.verification {
        writeln!(
            out,
            "git-root: {}",
            scalar(&summary.git_root.to_string_lossy())
        )?;
        if !summary.git_prefix.is_empty() {
            writeln!(out, "git-prefix: {}", scalar(&summary.git_prefix))?;
        }
        writeln!(
            out,
            "patch-argv: {} BEFORE AFTER --",
            source::PATCH_PREFIX.join(" ")
        )?;
    }
    let graph = &summary.graph;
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
    Ok(())
}

fn render_file(out: &mut String, record: &FileRecord) -> Result<()> {
    let file = &record.file;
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
    if let Some(delta) = &record.declarations {
        if delta.changes.is_empty() {
            if let Some(reason) = &delta.reason {
                write!(out, "  declarations unavailable · {}", scalar(reason))?;
                if let Some(side) = delta.endpoint {
                    write!(out, " ({})", endpoint(side))?;
                }
                if let Some(component) = &delta.component {
                    write!(out, " · install or update {}", scalar(component))?;
                } else {
                    out.push_str(" · check --patch");
                }
                out.push('\n');
            } else if matches!(
                delta.state,
                SyntaxState::Checked | SyntaxState::UnchangedSource
            ) {
                writeln!(out, "  = declarations unchanged")?;
            } else {
                writeln!(out, "  syntax: {}", delta.state.as_str())?;
            }
        } else {
            for change in &delta.changes {
                match (&change.before, &change.after) {
                    (Some(a), Some(b)) => writeln!(
                        out,
                        "  ~ {} → {}  L{}",
                        scalar(&a.header),
                        scalar(&b.header),
                        b.line
                    )?,
                    (Some(a), None) => writeln!(out, "  - {}  L{}", scalar(&a.header), a.line)?,
                    (None, Some(b)) => writeln!(out, "  + {}  L{}", scalar(&b.header), b.line)?,
                    _ => bail!("empty declaration change"),
                }
            }
            if matches!(delta.state, SyntaxState::Limited) {
                writeln!(out, "  declarations limited · check --patch")?;
            }
        }
    }
    if let Some(current) = &record.current {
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
                    anchor(out, "    ", side, at, None)?;
                }
            }
        }
    }
    if let Some(reference) = &record.verify_ref {
        writeln!(out, "  verify-ref: {reference}")?;
    } else if record.reference_unavailable {
        writeln!(out, "  verify-ref: unavailable")?;
    }
    if let Some(limit) = &record.evidence_limit {
        writeln!(out, "  evidence-limit: {limit}")?;
    }
    if !record.omitted.is_empty() {
        writeln!(
            out,
            "  evidence-omitted: {} (response_byte_limit)",
            record.omitted.join(", ")
        )?;
    }
    if let Some(patch) = &record.patch {
        writeln!(out, "  patch:")?;
        fenced_body(out, "diff", patch);
    } else if record.patch_state.as_deref() == Some("use_git_diff") {
        writeln!(out, "  patch: use patch-argv")?;
    }
    Ok(())
}

fn anchor(
    out: &mut String,
    indent: &str,
    side: &str,
    at: &Anchor,
    basis: Option<&Basis>,
) -> Result<()> {
    write!(
        out,
        "{indent}{side}: {} @{}:{}",
        scalar(&at.path),
        at.line,
        at.column
    )?;
    if !at.world.is_empty() && basis.is_none_or(|basis| basis.world != at.world) {
        write!(out, " world {}", scalar(&at.world))?;
    }
    if !at.module.is_empty() && basis.is_none_or(|basis| basis.module != at.module) {
        write!(out, " module {}", scalar(&at.module))?;
    }
    out.push('\n');
    Ok(())
}

fn check(
    out: &mut String,
    side: &str,
    check: &binding::Check,
    graph: Option<&Graph>,
) -> Result<()> {
    write!(out, "{side}-binding: {}", check.state)?;
    if let Some(reason) = &check.reason {
        write!(out, " {}", scalar(reason))?;
    }
    out.push('\n');
    if let Some(at) = &check.anchor {
        anchor(out, "  ", "anchor", at, check.basis.as_ref())?;
    }
    if let Some(basis) = &check.basis {
        writeln!(out, "  basis: {}", basis.source)?;
        let shares_graph = basis.source == "active_graph"
            && graph.is_some_and(|graph| {
                graph.revision == basis.revision && graph.profile.as_ref() == Some(&basis.profile)
            });
        if !shares_graph {
            writeln!(out, "  profile: {}", scalar(&basis.profile))?;
            if let Some(revision) = &basis.revision {
                writeln!(out, "  revision: {}", scalar(revision))?;
            }
        }
        writeln!(out, "  world: {}", scalar(&basis.world))?;
        writeln!(out, "  module: {}", scalar(&basis.module))?;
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

fn render_verification(out: &mut String, result: &Verified, graph: Option<&Graph>) -> Result<()> {
    writeln!(
        out,
        "verification: {} {}",
        result.relation.as_str(),
        result.outcome
    )?;
    writeln!(out, "correspondence: {}", result.correspondence)?;
    check(out, "before", &result.before, graph)?;
    check(out, "after", &result.after, graph)?;
    Ok(())
}
