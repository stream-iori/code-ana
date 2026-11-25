use codeana_contracts::protobuf::typescript::v1 as p;
use std::collections::BTreeMap;

pub const CAPABILITIES: [&str; 5] = [
    "SOURCE_DEFS",
    "REFERENCES",
    "CALLS",
    "COMMENTS",
    "AGGREGATE",
];
pub const NOT_ANALYZED: &str = "TYPESCRIPT_SOURCE_NOT_ANALYZED";

#[derive(Default)]
pub struct Quality {
    pub analyzed: bool,
    reasons: BTreeMap<&'static str, BTreeMap<String, i64>>,
}

impl Quality {
    pub fn declaration(&mut self, d: &p::DeclarationFact) {
        self.analyzed |= d.kind == "module";
        if d.parameter_property && !d.resolved {
            self.add(
                "TYPESCRIPT_PARAMETER_PROPERTY_BINDING_GAP",
                &["SOURCE_DEFS", "REFERENCES", "AGGREGATE"],
            );
        }
    }

    pub fn reference(&mut self, r: &p::ReferenceFact) {
        if r.resolution == "unknown" {
            self.add(
                "TYPESCRIPT_UNRESOLVED_REFERENCE",
                &["REFERENCES", "AGGREGATE"],
            );
        }
    }

    pub fn call(&mut self, c: &p::CallFact) {
        if matches!(
            c.reason.as_str(),
            "call_type_error" | "unresolved_signature"
        ) {
            self.add("TYPESCRIPT_UNRESOLVED_CALL", &["CALLS", "AGGREGATE"]);
        }
    }

    pub fn diagnostic(&mut self, d: &p::DiagnosticFact) {
        if d.severity == "error" || d.phase == "extract" {
            let capabilities: &[_] = match d.phase.as_str() {
                "syntax" => &CAPABILITIES,
                "context" => &["REFERENCES", "CALLS", "AGGREGATE"],
                _ if d.reason == "TYPESCRIPT_RESOLUTION_GAP" => {
                    &["REFERENCES", "CALLS", "AGGREGATE"]
                }
                _ if d.code == "TYPESCRIPT_TAGGED_TEMPLATE_UNSUPPORTED" => &["CALLS", "AGGREGATE"],
                _ => &["AGGREGATE"],
            };
            self.add(&d.reason, capabilities);
        }
    }

    fn add(&mut self, reason: &str, capabilities: &[&'static str]) {
        for &capability in capabilities {
            *self
                .reasons
                .entry(capability)
                .or_default()
                .entry(reason.into())
                .or_default() += 1;
        }
    }

    pub fn coverage(&self, capability: &str) -> (&'static str, BTreeMap<&str, i64>) {
        if !self.analyzed {
            ("unavailable", BTreeMap::from([(NOT_ANALYZED, 1)]))
        } else if let Some(reasons) = self.reasons.get(capability) {
            (
                "partial",
                reasons
                    .iter()
                    .map(|(reason, count)| (reason.as_str(), *count))
                    .collect(),
            )
        } else {
            ("complete", BTreeMap::new())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coverage_requires_program_evidence_and_keeps_unaffected_capabilities_complete() {
        let mut quality = Quality::default();
        for capability in CAPABILITIES {
            assert_eq!(quality.coverage(capability).0, "unavailable");
        }
        quality.declaration(&p::DeclarationFact {
            kind: "module".into(),
            ..Default::default()
        });
        for capability in CAPABILITIES {
            assert_eq!(quality.coverage(capability).0, "complete");
        }
        quality.diagnostic(&p::DiagnosticFact {
            severity: "error".into(),
            phase: "context".into(),
            reason: "TYPESCRIPT_CONTEXT_GAP".into(),
            ..Default::default()
        });
        assert_eq!(quality.coverage("SOURCE_DEFS").0, "complete");
        assert_eq!(quality.coverage("COMMENTS").0, "complete");
        for capability in ["CALLS", "REFERENCES", "AGGREGATE"] {
            assert_eq!(
                quality.coverage(capability),
                ("partial", BTreeMap::from([("TYPESCRIPT_CONTEXT_GAP", 1)]))
            );
        }
    }
}
