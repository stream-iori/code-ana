use codeana_model::compare::{Anchor, BindingKind};
use codeana_model::{FactKind, SourceRange};

pub(super) use codeana_model::compare::{Basis, Check, Target};

pub(super) type Position = (u32, u32);
pub(super) type Range = (Position, Position);

pub(super) fn range(raw: &SourceRange) -> Option<Range> {
    Some((
        (
            raw.begin_line?.try_into().ok()?,
            raw.begin_column?.try_into().ok()?,
        ),
        (
            raw.end_line?.try_into().ok()?,
            raw.end_column?.try_into().ok()?,
        ),
    ))
}

pub(super) fn contains((start, end): Range, at: Position) -> bool {
    start == at || (start < at && at < end)
}

pub(super) fn is_reference(relation: &str) -> bool {
    matches!(
        relation,
        "reads"
            | "writes"
            | "reads_writes"
            | "references"
            | "type_reference"
            | "imports"
            | "uses"
            | "instantiates"
    )
}

pub(super) fn binding_coverage(capability: &str, kind: BindingKind) -> bool {
    match capability {
        "COMMENTS" | "SOURCE_DEFS" => false,
        "CALLS" => kind == BindingKind::Call,
        "REFERENCES" => kind == BindingKind::Reference,
        _ => true,
    }
}

pub(super) fn relevant(kind: FactKind, relation: &str, requested: BindingKind) -> bool {
    match requested {
        BindingKind::Call => kind == FactKind::CallSite,
        BindingKind::Reference => {
            matches!(kind, FactKind::Relation | FactKind::Reference) && is_reference(relation)
        }
    }
}

pub(super) fn select<'a, T>(
    anchor: &Anchor,
    candidates: &'a [(Range, T)],
) -> std::result::Result<&'a T, &'static str> {
    let starts_at = candidates
        .iter()
        .any(|(range, _)| range.0 == anchor.position());
    let mut exact = candidates
        .iter()
        .filter(|(range, _)| !starts_at || range.0 == anchor.position());
    let Some((_, picked)) = exact.next() else {
        return Err("occurrence_not_verified");
    };
    if exact.next().is_some() {
        return Err("ambiguous_occurrence");
    }
    Ok(picked)
}
