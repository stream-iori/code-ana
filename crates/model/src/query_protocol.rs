//! Query inputs and evidence shared by invocation, paging, and delivery.
use crate::{DomainError, ErrorCode, Operation};
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceMode {
    #[default]
    Worktree,
    Archive,
}

impl fmt::Display for SourceMode {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::Worktree => "worktree",
            Self::Archive => "archive",
        })
    }
}
impl FromStr for SourceMode {
    type Err = DomainError;

    fn from_str(value: &str) -> Result<Self, DomainError> {
        match value {
            "worktree" => Ok(Self::Worktree),
            "archive" => Ok(Self::Archive),
            _ => Err(DomainError::new(
                ErrorCode::InvalidArgument,
                "invalid source mode",
            )),
        }
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorktreeSource {
    pub path: String,
    pub start_line: u32,
    pub end_line: u32,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReadBasis {
    pub source_mode: SourceMode,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub capture: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub world: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub scope: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub module: String,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct StageEvidence {
    pub stage: u32,
    pub operation: Operation,
    pub skipped: bool,
    pub enumeration: bool,
    pub semantic: bool,
    pub limits: Vec<String>,
    pub reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<QueryAction>,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryAction {
    RetryPlan,
    RefineBranch,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BatchInput {
    /// CLI plan shorthand, expanded before admission and transmission.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub selector: String,
    pub project: String,
    pub revision: String,
    pub scope: String,
    pub module: String,
    pub world: String,
    pub branches: Vec<BatchBranch>,
    pub join: Option<BatchJoin>,
    pub deadline_seconds: u64,
    pub max_output_bytes: u64,
    pub max_records: u32,
    pub request_id: String,
    #[serde(skip)]
    pub compact_text: bool,
    #[serde(skip)]
    pub strict: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BatchBranch {
    pub relation: String,
    pub algorithm: crate::DispatchAlgorithm,
    pub analysis_world: crate::AnalysisWorld,
    pub name: String,
    pub operation: Operation,
    pub selector: String,
    pub direction: crate::Direction,
    pub unique: bool,
    pub before: Option<u32>,
    pub after: Option<u32>,
    pub owner: bool,
    pub source_mode: Option<SourceMode>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BatchJoin {
    pub calls: String,
    pub call_sites: String,
}

/// Common ingress for interactive queries. A single request may describe a pipeline,
/// a branch comparison, or a frozen continuation.
#[derive(Debug)]
pub enum QueryPlan {
    Single(Box<crate::TaskInput>),
    Batch(Box<BatchInput>),
}
