//! Comparison evidence before applying a text or structured projection.
use super::{Anchor, BindingKind, Verification};
use crate::{ExternalOrigin, SourceRange};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Before,
    After,
}
impl Side {
    pub const ALL: [Self; 2] = [Self::Before, Self::After];
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Commits {
    pub before: String,
    pub after: String,
}
impl Commits {
    pub fn at(&self, endpoint: Side) -> &str {
        match endpoint {
            Side::Before => &self.before,
            Side::After => &self.after,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileChange {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub similarity: Option<u8>,
    pub before_path: Option<String>,
    pub after_path: Option<String>,
    pub before_mode: String,
    pub after_mode: String,
    #[serde(skip)]
    pub before_oid: String,
    #[serde(skip)]
    pub after_oid: String,
}

impl FileChange {
    pub fn path(&self, endpoint: Side) -> Option<&str> {
        match endpoint {
            Side::Before => self.before_path.as_deref(),
            Side::After => self.after_path.as_deref(),
        }
    }

    pub fn blobs(&self) -> [Option<(&str, &str)>; 2] {
        let wanted = |mode: &str| matches!(mode, "100644" | "100755");
        [
            self.before_path
                .as_deref()
                .filter(|_| wanted(&self.before_mode))
                .map(|p| (p, self.before_oid.as_str())),
            self.after_path
                .as_deref()
                .filter(|_| wanted(&self.after_mode))
                .map(|p| (p, self.after_oid.as_str())),
        ]
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Graph {
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    pub matched_endpoints: Vec<Side>,
    pub unobserved_endpoints: Vec<Side>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Observations {
    pub state: String,
    pub relations: Vec<Relation>,
    pub limited: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verify_candidate: Option<Verification>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Relation {
    pub relation: String,
    pub path: String,
    pub world: String,
    pub range: Option<SourceRange>,
    pub target: String,
    pub status: String,
    pub direction: String,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Target {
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

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Check {
    pub state: String,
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
            state: "unknown".into(),
            reason: Some(reason.into()),
            anchor: anchor.cloned(),
            basis: None,
            targets: vec![],
        }
    }

    pub fn verified(anchor: &Anchor, basis: Basis, target: Target) -> Self {
        Self {
            state: "verified".into(),
            reason: None,
            anchor: Some(anchor.clone()),
            basis: Some(basis),
            targets: vec![target],
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Basis {
    pub source: String,
    pub profile: String,
    pub world: String,
    pub module: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ComparisonRow {
    Comparison(Summary),
    File(FileRecord),
    Verification(Verified),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Summary {
    pub commits: Commits,
    pub file_count: usize,
    pub git_root: PathBuf,
    pub graph: Graph,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub git_prefix: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub verification: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub follow_up: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeclarationDelta {
    pub state: SyntaxState,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub component: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub endpoint: Option<Side>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub before_parser: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub after_parser: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub changes: Vec<DeclarationChange>,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyntaxState {
    UnsupportedSource,
    UnchangedSource,
    SyntaxUnavailable,
    Limited,
    Checked,
}
impl SyntaxState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnsupportedSource => "unsupported_source",
            Self::UnchangedSource => "unchanged_source",
            Self::SyntaxUnavailable => "syntax_unavailable",
            Self::Limited => "limited",
            Self::Checked => "checked",
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeclarationChange {
    pub change: String,
    pub before: Option<Declaration>,
    pub after: Option<Declaration>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Declaration {
    pub scope: Vec<String>,
    pub kind: String,
    pub name: String,
    pub header: String,
    pub line: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileRecord {
    #[serde(flatten)]
    pub file: FileChange,
    pub git_diff: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patch_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub declarations: Option<DeclarationDelta>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<Observations>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence_limit: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub omitted: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verify_ref: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reference_unavailable: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Verified {
    pub relation: BindingKind,
    pub correspondence: String,
    pub before: Check,
    pub after: Check,
    pub outcome: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SavedVerification {
    pub created: u64,
    pub commits: Commits,
    pub revision: String,
    pub profile: String,
    pub verification: Verification,
}
