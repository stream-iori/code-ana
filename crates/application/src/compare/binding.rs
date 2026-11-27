use super::*;
use codeana_model::compare::{Anchor, BindingKind};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub(super) struct Target {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact: Option<String>,
}

impl Target {
    pub fn from_parts(id: String, origin: Option<&ExternalOrigin>) -> Option<Self> {
        let artifact = if id.starts_with("external:") {
            origin
                .and_then(|o| o.sha256.clone())
                .filter(|sha| sha.len() == 64)
                .map(Some)?
        } else {
            None
        };
        (!id.is_empty()).then_some(Self { id, artifact })
    }
}

#[derive(Serialize)]
pub(super) struct Check {
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor: Option<Anchor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub basis: Option<Basis>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<Target>,
}

impl Check {
    pub fn missing(reason: impl Into<String>, anchor: Option<&Anchor>) -> Self {
        Self {
            state: "unknown",
            reason: Some(reason.into()),
            anchor: anchor.cloned(),
            basis: None,
            targets: vec![],
        }
    }

    pub fn verified(anchor: &Anchor, basis: Basis, target: Target) -> Self {
        Self {
            state: "verified",
            reason: None,
            anchor: Some(anchor.clone()),
            basis: Some(basis),
            targets: vec![target],
        }
    }
}

#[derive(Serialize)]
pub(super) struct Basis {
    pub source: &'static str,
    pub profile: String,
    pub world: String,
    pub module: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}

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
