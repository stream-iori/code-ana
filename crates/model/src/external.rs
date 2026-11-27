use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalTargetKind {
    Class,
    Interface,
    Enum,
    Annotation,
    Record,
    Method,
    Constructor,
    Function,
    Field,
    Property,
    Variable,
    Type,
    Trait,
    Module,
    Macro,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalOriginKind {
    Jar,
    Jdk,
    Crate,
    PythonModule,
    PythonStub,
    JsPackage,
    JsDeclaration,
    StandardLibrary,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalOrigin {
    pub kind: ExternalOriginKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// Evidence supplied by the binding provider for a particular external target.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalTargetEvidence {
    pub target_kind: ExternalTargetKind,
    pub target_origin: ExternalOrigin,
}

impl ExternalTargetEvidence {
    pub fn consensus<'a>(items: impl IntoIterator<Item = &'a Self>) -> Self {
        let mut items = items.into_iter();
        let Some(first) = items.next() else {
            return Self::default();
        };
        let mut result = first.clone();
        for item in items {
            if item.target_kind != first.target_kind {
                result.target_kind = ExternalTargetKind::Unknown;
            }
            if item.target_origin != first.target_origin {
                result.target_origin = ExternalOrigin::default();
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflicting_origins_keep_an_agreed_target_kind() {
        let method = |identity: &str| ExternalTargetEvidence {
            target_kind: ExternalTargetKind::Method,
            target_origin: ExternalOrigin {
                kind: ExternalOriginKind::Jar,
                identity: Some(identity.into()),
                sha256: None,
            },
        };
        let a = method("fixture:lib:1");
        let b = method("fixture:lib:2");
        let ambiguous = ExternalTargetEvidence::consensus([&a, &b]);
        assert_eq!(ambiguous.target_kind, ExternalTargetKind::Method);
        assert_eq!(ambiguous.target_origin.kind, ExternalOriginKind::Unknown);

        let mut field = a.clone();
        field.target_kind = ExternalTargetKind::Field;
        let ambiguous = ExternalTargetEvidence::consensus([&a, &field]);
        assert_eq!(ambiguous.target_kind, ExternalTargetKind::Unknown);
        assert_eq!(ambiguous.target_origin, a.target_origin);
    }
}
