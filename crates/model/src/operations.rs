//! Stable maintenance and index results, independent of SQLite.
use crate::{Evidence, Fact, Revision};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
/// How to handle a damaged copy of a captured source with the same digest.
#[derive(Default)]
pub enum BlobInstallPolicy {
    #[default]
    Preserve,
    RepairMatching {
        project: String,
    },
}

/// Startup owns all unfinished jobs. Online repair may revisit only deferred ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryScope {
    AllUnfinished,
    PendingOnly,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphFault {
    pub target: String,
    pub state: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphIssue {
    pub target: String,
    pub state: String,
    pub reason: String,
    pub action: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GcResult<Issue = GraphIssue> {
    pub blob_gc_skipped: bool,
    pub graph_issues: Vec<Issue>,
    pub execute: bool,
    pub protected: BTreeSet<String>,
    pub blobs: Vec<String>,
    pub expired_objects: BTreeSet<(String, String)>,
    pub retained_graph_bytes: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryResult<Issue = GraphIssue> {
    pub graph_issues: Vec<Issue>,
    pub execute: bool,
    pub orphans: Vec<String>,
    pub pending: Vec<String>,
}
#[derive(Clone, Default)]
pub struct IndexSummary {
    pub statistics: CandidateStatistics,
    /// Task-local diagnostics; never part of Fact IR or the worker protocol.
    pub phase_ms: BTreeMap<String, u64>,
    pub fact_count: u64,
    pub counts: BTreeMap<String, u64>,
    pub diagnostic_total: u64,
    pub diagnostic_rows: u64,
    pub diagnostic_sampled_occurrences: u64,
    pub diagnostic_groups: BTreeMap<String, u64>,
    pub diagnostic_groups_omitted: u64,
    pub diagnostic_samples: Vec<Fact>,
    pub evidence: Evidence,
    pub analysis_mode: Option<String>,
    pub classpath_status: Option<String>,
}
#[derive(Debug, PartialEq, Eq)]
pub struct IndexCommit {
    pub revision: String,
    pub manifest: String,
    pub producer: String,
}

impl From<&Revision> for IndexCommit {
    fn from(revision: &Revision) -> Self {
        Self {
            revision: revision.id.clone(),
            manifest: revision.manifest.id(),
            producer: revision.producer.clone(),
        }
    }
}

pub enum IndexPublicationOutcome {
    Committed {
        revision: Box<Revision>,
        summary: Box<IndexSummary>,
    },
    Rejected(Box<IndexSummary>),
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct CandidateStatistics {
    pub analyzed_indexes: u64,
    pub elapsed_ms: u64,
    pub warnings: Vec<String>,
}
