//! Text receipt for a batch, encoded from the same row prefix as its links.
use super::{Link, Projected, RenderContext, Rows};
use crate::presentation::{batch_records, scalar, value_text};
use anyhow::Result;
use codeana_model::{DeliveryState, TaskResult};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
};

pub(super) fn render(
    context: &RenderContext<'_>,
    branches: &[Projected],
    counts: &[usize],
    join: Option<(usize, usize)>,
    links: &[&Link],
    partial: bool,
) -> Result<Option<Vec<u8>>> {
    let mut out = String::new();
    writeln!(
        out,
        "batch: {} {}",
        scalar(context.request_id),
        if partial { "partial" } else { "complete" }
    )?;
    writeln!(
        out,
        "revision: {}\nworld: {}",
        scalar(context.revision),
        scalar(context.world)
    )?;
    if context.stale {
        out.push_str("stale: Workspace changes confirmed. Change scope is unknown.\n");
    }
    let mut site_refs = BTreeMap::<usize, BTreeMap<&str, String>>::new();
    let mut referenced_sites = BTreeSet::new();
    if let Some((_, sites)) = join {
        for link in links {
            if referenced_sites.insert(link.site_index) {
                site_refs
                    .entry(link.relation_index + 1)
                    .or_default()
                    .insert(
                        link.site_id.as_str(),
                        format!("{}[{}]", branches[sites].branch.name, link.site_index + 1),
                    );
            }
        }
    }
    for (index, (branch, &count)) in branches.iter().zip(counts).enumerate() {
        let result = &branch.result;
        let delivery = &result.output.delivery;
        let evidence = &result.output.evidence;
        write!(
            out,
            "branch {} ({}): {count}",
            branch.branch.name, branch.branch.request.command.operation
        )?;
        if let Some(total) = delivery.total {
            write!(out, " / {total}")?;
        }
        let state = match delivery.state {
            DeliveryState::Complete => "complete",
            DeliveryState::Partial => "partial",
            DeliveryState::Failed => "failed",
            DeliveryState::Page => unreachable!("batch never pages"),
        };
        writeln!(out, " {state}")?;
        if let Some(limit) = branch.delivery_limit(count) {
            writeln!(out, "  delivery-limit: {limit}")?;
        }
        if let Some(basis) = &evidence.basis {
            crate::presentation::read_basis_text(&mut out, basis, "  ");
        }
        if let Some(action) = branch.next(count) {
            writeln!(out, "  next: {}", crate::presentation::action_text(action))?;
        }
        if !evidence.enumeration {
            writeln!(
                out,
                "  enumeration: {}",
                if evidence.limits.is_empty() {
                    "unknown"
                } else {
                    "limited"
                }
            )?;
        }
        if !evidence.semantic {
            writeln!(out, "  semantic: {}", result.assessment)?;
        }
        for reason in &evidence.reasons {
            writeln!(out, "  reason: {}", scalar(reason))?;
        }
        for limit in &evidence.limits {
            writeln!(out, "  limit: {}", scalar(limit))?;
        }
        if let Some(usage) = &evidence.resource_usage {
            out.push_str("  resource-usage\n");
            value_text(&mut out, &serde_json::to_value(usage)?, 4);
        }
        error(&mut out, result)?;
        if out.len() > context.limit {
            return Ok(None);
        }
        let Rows::Text(rows) = &branch.rows else {
            unreachable!("batch format")
        };
        let numbered = join.is_some_and(|(a, b)| index == a || index == b);
        out.push_str(&batch_records(
            &branch.branch.request,
            result,
            &rows[..count],
            numbered,
            if join.is_some_and(|(calls, _)| index == calls) {
                std::mem::take(&mut site_refs)
            } else {
                BTreeMap::new()
            },
        )?);
        if out.len() > context.limit {
            return Ok(None);
        }
    }
    if let Some((a, b)) = join {
        for link in links {
            writeln!(
                out,
                "link: {}[{}] -> {}[{}]",
                branches[a].branch.name,
                link.relation_index + 1,
                branches[b].branch.name,
                link.site_index + 1
            )?;
        }
    }
    out.push_str("end\n");
    Ok((out.len() <= context.limit).then(|| out.into_bytes()))
}

fn error(out: &mut String, result: &TaskResult) -> Result<()> {
    if result.code.as_str() != "OK" {
        write!(out, "error: {}", result.code)?;
        let message = result
            .message
            .strip_prefix(result.code.as_str())
            .unwrap_or(&result.message)
            .trim_start_matches([':', ' ']);
        if !message.is_empty() {
            write!(out, ": {}", scalar(message))?;
        }
        out.push('\n');
    }
    if let Some(change) = &result.revision_change {
        writeln!(
            out,
            "expected-revision: {}\ncurrent-revision: {}",
            scalar(&change.expected),
            scalar(&change.current)
        )?;
    }
    Ok(())
}

pub(super) fn binding_failure(request_id: &str, result: &TaskResult) -> Result<Vec<u8>> {
    let mut out = String::new();
    writeln!(out, "batch: {} failed", scalar(request_id))?;
    error(&mut out, result)?;
    out.push_str("end\n");
    Ok(out.into_bytes())
}
