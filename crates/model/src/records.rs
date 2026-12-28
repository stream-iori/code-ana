//! Typed query records. JSON is encoded only for persistence and presentation.
use crate::{Fact, Span};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "record_type", content = "record")]
pub enum Record {
    Fact(Box<FactRecord>),
    Call(CallRelation),
    Trace(TracePath),
    Dispatch(DispatchCandidate),
    Source(SourceSnippet),
    SourceLink(SourceLink),
    Text(TextMatch),
    Comment(Box<crate::CommentMatch>),
    Project(ProjectOverview),
    Group(OverviewGroup),
    /// Already rendered operation or historical data. Never a pipeline input.
    Display(DisplayRecord),
    Compare(Box<crate::compare::ComparisonRow>),
}

/// Structural endpoints. A particular record may still lack the selected value.
#[derive(Clone, Copy)]
pub enum RecordEndpoints {
    None,
    Fact,
    Call,
    Trace,
    Dispatch,
    Comment,
}

impl RecordEndpoints {
    pub const fn supports(self, endpoint: crate::Endpoint) -> bool {
        use crate::Endpoint::*;
        match self {
            Self::None => false,
            Self::Fact => !matches!(endpoint, Site),
            Self::Call => !matches!(endpoint, Entity),
            Self::Trace => matches!(endpoint, Caller | Parent | Callee | Target),
            Self::Dispatch => matches!(endpoint, Callee | Target),
            Self::Comment => matches!(endpoint, Entity),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DisplayRecord(serde_json::Value);
impl DisplayRecord {
    pub fn value(&self) -> &serde_json::Value {
        &self.0
    }
}
impl Record {
    /// All stored and transmitted records require the tagged schema.
    pub fn decode_current(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        let mut decoder = serde_json::Deserializer::from_slice(bytes);
        let record = Self::deserialize(&mut decoder)?;
        decoder.end()?;
        Ok(record)
    }
    pub fn display<T: Serialize>(value: &T) -> Result<Self, serde_json::Error> {
        Ok(Self::Display(DisplayRecord(serde_json::to_value(value)?)))
    }
    /// The public text contract stays independent of the persisted enum layout.
    pub fn wire(&self) -> Result<serde_json::Value, serde_json::Error> {
        match self {
            Self::Fact(_) | Self::Call(_) => {
                let mut row = match self {
                    Self::Fact(v) => serde_json::to_value(v)?,
                    Self::Call(v) => serde_json::to_value(v)?,
                    _ => unreachable!(),
                };
                if let Some(fields) = row.as_object_mut() {
                    fields.remove("reference_width");
                }
                Ok(row)
            }
            Self::Trace(v) => serde_json::to_value(v),
            Self::Dispatch(v) => {
                let mut value = serde_json::to_value(v)?;
                let fields = value.as_object_mut().expect("typed record object");
                fields.remove("modeled");
                if let Some(modeled) = &v.modeled {
                    fields.insert(
                        "operation".into(),
                        serde_json::to_value(&modeled.operation)?,
                    );
                    fields.insert("basis".into(), serde_json::to_value(&modeled.basis)?);
                    fields.insert(
                        "recovery_phase".into(),
                        serde_json::to_value(modeled.recovery_phase)?,
                    );
                }
                Ok(value)
            }
            Self::Source(v) => serde_json::to_value(v),
            Self::SourceLink(v) => serde_json::to_value(v),
            Self::Text(v) => serde_json::to_value(v),
            Self::Comment(v) => serde_json::to_value(v),
            Self::Project(v) => serde_json::to_value(v),
            Self::Group(v) => serde_json::to_value(v),
            Self::Display(v) => Ok(v.0.clone()),
            Self::Compare(v) => serde_json::to_value(v),
        }
    }
    pub fn endpoint(&self, endpoint: crate::Endpoint) -> Result<Vec<&str>, crate::DomainError> {
        use crate::Endpoint;
        let missing = || {
            crate::DomainError::new(
                crate::ErrorCode::PipelineEndpointUnavailable,
                endpoint.to_string(),
            )
        };
        let shape = match self {
            Self::Fact(_) => RecordEndpoints::Fact,
            Self::Call(_) => RecordEndpoints::Call,
            Self::Trace(_) => RecordEndpoints::Trace,
            Self::Dispatch(_) => RecordEndpoints::Dispatch,
            Self::Comment(_) => RecordEndpoints::Comment,
            Self::Project(_)
            | Self::Group(_)
            | Self::SourceLink(_)
            | Self::Source(_)
            | Self::Text(_)
            | Self::Display(_)
            | Self::Compare(_) => RecordEndpoints::None,
        };
        if !shape.supports(endpoint) {
            return Err(missing());
        }
        let id: &str = match (self, endpoint) {
            (Self::Fact(v), Endpoint::Entity) => &v.fact.id,
            (Self::Fact(v), Endpoint::Caller) => &v.fact.caller,
            (Self::Fact(v), Endpoint::Parent) => v.fact.input_id(),
            (Self::Fact(v), Endpoint::Callee | Endpoint::Target) => &v.fact.target,
            (Self::Call(v), Endpoint::Caller | Endpoint::Parent) => &v.from,
            (Self::Call(v), Endpoint::Callee | Endpoint::Target) => &v.to,
            (Self::Trace(v), Endpoint::Caller | Endpoint::Parent) => &v.from,
            (Self::Trace(v), Endpoint::Callee | Endpoint::Target) => &v.to,
            (Self::Dispatch(v), Endpoint::Callee | Endpoint::Target) => {
                v.target.as_ref().ok_or_else(missing)?
            }
            (Self::Comment(v), Endpoint::Entity) => {
                return Ok(v
                    .links
                    .iter()
                    .filter(|link| {
                        matches!(
                            link.relation,
                            crate::CommentRelation::Documents
                                | crate::CommentRelation::EnclosingCallable
                        )
                    })
                    .filter_map(|link| link.declaration.as_ref().map(|id| id.as_str()))
                    .collect());
            }
            (Self::Call(v), Endpoint::Site) => {
                return Ok(v.sites.iter().map(String::as_str).collect());
            }
            _ => return Err(missing()),
        };
        if id.is_empty() {
            return Err(missing());
        }
        Ok(vec![id])
    }
    /// Stable query order uses semantic identity, independent of JSON presentation.
    /// Equal keys retain producer order and multiplicity.
    pub fn query_cmp(&self, other: &Self) -> std::cmp::Ordering {
        fn family(record: &Record) -> u8 {
            match record {
                Record::Fact(_) => 0,
                Record::Call(_) => 1,
                Record::Trace(_) => 2,
                Record::Dispatch(_) => 3,
                Record::Source(_) => 4,
                Record::SourceLink(_) => 11,
                Record::Text(_) => 5,
                Record::Project(_) => 6,
                Record::Group(_) => 7,
                Record::Display(_) => 8,
                Record::Comment(_) => 9,
                Record::Compare(_) => 10,
            }
        }
        let order = family(self).cmp(&family(other));
        if order != std::cmp::Ordering::Equal {
            return order;
        }
        match (self, other) {
            (Self::Fact(a), Self::Fact(b)) => {
                (&a.fact.owner.world, &a.fact.id).cmp(&(&b.fact.owner.world, &b.fact.id))
            }
            (Self::Call(a), Self::Call(b)) => (&a.from, &a.to, &a.kind, a.depth, &a.sites)
                .cmp(&(&b.from, &b.to, &b.kind, b.depth, &b.sites)),
            (Self::Trace(a), Self::Trace(b)) => (&a.from, &a.to, &a.nodes)
                .cmp(&(&b.from, &b.to, &b.nodes))
                .then_with(|| {
                    for (a, b) in a.hops.iter().zip(&b.hops) {
                        let order = (&a.from, &a.to, &a.kind, a.depth, &a.sites)
                            .cmp(&(&b.from, &b.to, &b.kind, b.depth, &b.sites));
                        if order != std::cmp::Ordering::Equal {
                            return order;
                        }
                    }
                    a.hops.len().cmp(&b.hops.len())
                }),
            (Self::Dispatch(a), Self::Dispatch(b)) => (
                &a.world,
                &a.call_site,
                &a.target,
                &a.binding,
                &a.candidate,
                &a.algorithm,
            )
                .cmp(&(
                    &b.world,
                    &b.call_site,
                    &b.target,
                    &b.binding,
                    &b.candidate,
                    &b.algorithm,
                )),
            (Self::Source(a), Self::Source(b)) => (&a.path, &a.fragment, a.span.start, a.span.end)
                .cmp(&(&b.path, &b.fragment, b.span.start, b.span.end)),
            (Self::Comment(a), Self::Comment(b)) => (
                &a.comment.source_file,
                a.comment.range.byte_start,
                a.comment.range.byte_end,
                &a.comment.world,
                &a.comment.id,
            )
                .cmp(&(
                    &b.comment.source_file,
                    b.comment.range.byte_start,
                    b.comment.range.byte_end,
                    &b.comment.world,
                    &b.comment.id,
                )),
            (Self::Text(a), Self::Text(b)) => (&a.path, a.line).cmp(&(&b.path, b.line)),
            (Self::Group(a), Self::Group(b)) => (
                &a.module,
                &a.package,
                &a.target_package,
                &a.relation,
            )
                .cmp(&(&b.module, &b.package, &b.target_package, &b.relation)),
            _ => std::cmp::Ordering::Equal,
        }
    }
    pub fn source_key(&self) -> Option<(&str, u64)> {
        match self {
            Self::Source(v) => Some((&v.path, v.span.start)),
            _ => None,
        }
    }
}
impl From<Fact> for Record {
    fn from(fact: Fact) -> Self {
        Self::Fact(Box::new(FactRecord {
            reference_width: 0,
            site_evidence: None,
            call_targets: Vec::new(),
            fact,
            depth: None,
            runtime_implementation: None,
            comment_hits: Vec::new(),
        }))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteEvidence {
    pub binding: crate::FactStatus,
    pub binding_complete: bool,
    pub enumeration: CandidateEnumeration,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CandidateEnumeration {
    NotRequested,
    Complete,
    Partial,
    Limited,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FactRecord {
    #[serde(default)]
    pub reference_width: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_evidence: Option<SiteEvidence>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub call_targets: Vec<Fact>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comment_hits: Vec<crate::CommentMatch>,
    #[serde(flatten)]
    pub fact: Fact,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_implementation: Option<RuntimeImplementation>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeImplementation {
    pub instantiability: String,
    pub reason: String,
    pub proof: Vec<String>,
    pub depth: u32,
    pub world: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallRelation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_name: Option<String>,
    #[serde(default)]
    pub reference_width: u8,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locations: Vec<CallSiteLocation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recursion: Option<Recursion>,
    pub from: String,
    pub to: String,
    pub sites: Vec<String>,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_kind: Option<crate::ExternalTargetKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_origin: Option<crate::ExternalOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth: Option<u32>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallSiteLocation {
    pub id: String,
    pub path: String,
    pub range: Option<crate::SourceRange>,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Recursion {
    Direct,
}
impl CallRelation {
    pub fn recursion_for(from: &str, to: &str) -> Option<Recursion> {
        (!from.is_empty() && from == to).then_some(Recursion::Direct)
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TracePath {
    pub from: String,
    pub to: String,
    pub nodes: Vec<String>,
    pub hops: Vec<CallRelation>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WiringEvidence {
    pub injection_point: String,
    pub wire: String,
    pub qualifier: Option<String>,
    pub resource_name: Option<String>,
    pub matching_bean: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DispatchCandidate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_evidence: Option<SiteEvidence>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wiring: Vec<WiringEvidence>,
    pub call_site: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<crate::FactStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding_origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub algorithm: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis_world: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub type_proof: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modeled: Option<ModeledBinding>,
    pub proof: Vec<String>,
    pub possible: bool,
    pub world: String,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModeledBinding {
    pub operation: Option<String>,
    pub basis: Option<String>,
    pub recovery_phase: Option<u32>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceLink {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_evidence: Option<SiteEvidence>,
    pub input_rows: Vec<u32>,
    pub call_site: Option<String>,
    pub target: String,
    pub fragment: Option<String>,
    pub reason: Option<String>,
    pub next: Option<crate::QueryAction>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceSnippet {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fragment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<crate::SourceRange>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub language: String,
    pub path: String,
    pub hash: String,
    pub span: Span,
    pub text: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextLine {
    pub line: usize,
    pub text: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextMatch {
    pub path: String,
    pub line: usize,
    pub text: String,
    pub hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_before: Option<Vec<TextLine>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_after: Option<Vec<TextLine>>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectOverview {
    pub counts: BTreeMap<String, u64>,
    pub sources: usize,
    pub profile: String,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OverviewGroup {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_package: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relation: Option<String>,
    pub count: u64,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tagged_records_round_trip_and_untagged_data_is_invalid() {
        let record = Record::display(&serde_json::json!({"count":2})).unwrap();
        let bytes = serde_json::to_vec(&record).unwrap();
        assert_eq!(
            Record::decode_current(&bytes).unwrap().wire().unwrap()["count"],
            2
        );
        assert!(serde_json::from_str::<Record>(r#"{"count":2}"#).is_err());
        assert!(Record::decode_current(br#"{"record_type":"invalid","record":{}}"#).is_err());
    }

    #[test]
    fn direct_recursion_requires_equal_nonempty_ids() {
        assert_eq!(
            CallRelation::recursion_for("A#m()", "A#m()"),
            Some(Recursion::Direct)
        );
        for (from, to) in [
            ("", ""),
            ("A#m()", "A#m(int)"),
            ("A#m()", "B#m()"),
            ("A#m()", "B#n()"),
        ] {
            assert_eq!(CallRelation::recursion_for(from, to), None);
        }
        let old: CallRelation =
            serde_json::from_str(r#"{"from":"a","to":"b","sites":[],"kind":"resolved_call"}"#)
                .unwrap();
        assert!(old.recursion.is_none());
        assert!(
            serde_json::to_value(old)
                .unwrap()
                .get("recursion")
                .is_none()
        );
    }
    #[test]
    fn query_order_uses_identity_and_keeps_equal_records() {
        let fact = |id: &str, name: &str| -> Record {
            serde_json::from_value::<Fact>(serde_json::json!({"id":id,"kind":"declaration","owner":{"world":"w","producer":"p","kind":"source","id":"a"},"name":name})).unwrap().into()
        };
        let mut records = [fact("b", "A"), fact("a", "Z"), fact("a", "A")];
        records.sort_by(Record::query_cmp);
        let names = records
            .iter()
            .map(|record| match record {
                Record::Fact(value) => value.fact.name.as_str(),
                _ => unreachable!(),
            })
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["Z", "A", "A"]);
        let mut calls = [
            Record::Call(CallRelation {
                from_name: None,
                to_name: None,
                reference_width: 0,
                locations: Vec::new(),
                recursion: None,
                from: "b".into(),
                to: "a".into(),
                kind: "calls".into(),
                sites: vec![],
                target_kind: None,
                target_origin: None,
                depth: None,
            }),
            Record::Call(CallRelation {
                from_name: None,
                to_name: None,
                reference_width: 0,
                locations: Vec::new(),
                recursion: None,
                from: "a".into(),
                to: "b".into(),
                kind: "calls".into(),
                sites: vec![],
                target_kind: None,
                target_origin: None,
                depth: None,
            }),
        ];
        calls.sort_by(Record::query_cmp);
        assert_eq!(
            calls[0].endpoint(crate::Endpoint::Caller).unwrap(),
            vec!["a"]
        );
    }
    #[test]
    fn endpoints_are_typed_and_display_records_cannot_enter_a_pipeline() {
        let record = Record::Call(CallRelation {
            from_name: None,
            to_name: None,
            reference_width: 0,
            locations: Vec::new(),
            recursion: None,
            from: "a".into(),
            to: "b".into(),
            sites: vec!["s1".into(), "s2".into()],
            kind: "resolved_call".into(),
            target_kind: None,
            target_origin: None,
            depth: Some(1),
        });
        assert_eq!(record.endpoint(crate::Endpoint::Caller).unwrap(), vec!["a"]);
        assert_eq!(record.endpoint(crate::Endpoint::Target).unwrap(), vec!["b"]);
        assert_eq!(
            record.endpoint(crate::Endpoint::Site).unwrap(),
            vec!["s1", "s2"]
        );
        assert!(record.endpoint(crate::Endpoint::Entity).is_err());
        let persisted = serde_json::to_vec(&record).unwrap();
        let restored: Record = serde_json::from_slice(&persisted).unwrap();
        assert_eq!(restored.wire().unwrap(), record.wire().unwrap());
        let display = Record::display(&record.wire().unwrap()).unwrap();
        assert_eq!(display.wire().unwrap(), record.wire().unwrap());
        assert!(display.endpoint(crate::Endpoint::Target).is_err());
    }

    #[test]
    fn dispatch_and_trace_endpoints_match_their_record_shapes() {
        use crate::Endpoint::*;
        let trace = Record::Trace(TracePath {
            from: "main".into(),
            to: "run".into(),
            nodes: vec!["main".into(), "run".into()],
            hops: vec![],
        });
        let dispatch = Record::Dispatch(DispatchCandidate {
            call_site: "site".into(),
            target: Some("run".into()),
            ..Default::default()
        });
        for (shape, record, expected) in [
            (
                RecordEndpoints::Trace,
                trace,
                vec![
                    (Caller, "main"),
                    (Parent, "main"),
                    (Callee, "run"),
                    (Target, "run"),
                ],
            ),
            (
                RecordEndpoints::Dispatch,
                dispatch,
                vec![(Callee, "run"), (Target, "run")],
            ),
        ] {
            for endpoint in [Entity, Caller, Parent, Callee, Target, Site] {
                let id = expected
                    .iter()
                    .find_map(|(kind, id)| (*kind == endpoint).then_some(*id));
                assert_eq!(shape.supports(endpoint), id.is_some());
                match id {
                    Some(value) => assert_eq!(record.endpoint(endpoint).unwrap(), [value]),
                    None => assert_eq!(
                        record.endpoint(endpoint).unwrap_err().code,
                        crate::ErrorCode::PipelineEndpointUnavailable,
                    ),
                }
            }
        }
        let unresolved = Record::Dispatch(DispatchCandidate {
            call_site: "site".into(),
            ..Default::default()
        });
        assert_eq!(
            unresolved.endpoint(Callee).unwrap_err().code,
            crate::ErrorCode::PipelineEndpointUnavailable
        );
    }
}

/// Sorting policy of the frozen current result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryOrderPolicy {
    BusinessV1,
    PublicIdV1,
    SourceLinesV1,
}
impl QueryOrderPolicy {
    pub fn for_operation(operation: crate::Operation) -> Self {
        match operation {
            crate::Operation::SearchCode => Self::PublicIdV1,
            crate::Operation::SearchText => Self::SourceLinesV1,
            _ => Self::BusinessV1,
        }
    }
}
