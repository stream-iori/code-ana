//! User-facing actions are chosen here, after storage has classified the failure.
use codeana_model::{DomainError, ErrorCode, GcResult, GraphFault, GraphIssue, RecoveryResult};

const RESTORE_GRAPH: &str = "Restore the matching facts.db and journal, then run storage recover --apply while idle or restart. Otherwise rebuild in a new home.";

pub(crate) fn issues(faults: Vec<GraphFault>) -> Vec<GraphIssue> {
    faults
        .into_iter()
        .map(|fault| GraphIssue {
            target: fault.target,
            state: fault.state,
            reason: fault.reason,
            action: RESTORE_GRAPH.into(),
        })
        .collect()
}

pub(crate) fn gc(result: GcResult<GraphFault>) -> GcResult {
    GcResult {
        graph_issues: issues(result.graph_issues),
        blob_gc_skipped: result.blob_gc_skipped,
        execute: result.execute,
        protected: result.protected,
        blobs: result.blobs,
        expired_objects: result.expired_objects,
        retained_graph_bytes: result.retained_graph_bytes,
    }
}

pub(crate) fn recovery_result(result: RecoveryResult<GraphFault>) -> RecoveryResult {
    RecoveryResult {
        graph_issues: issues(result.graph_issues),
        execute: result.execute,
        orphans: result.orphans,
        pending: result.pending,
    }
}

pub(crate) fn archive_error(path: &str, hash: &str) -> DomainError {
    DomainError::new(
        ErrorCode::CorruptBlob,
        format!("path={path} hash={hash} restore matching source and run index build --full"),
    )
}

pub(crate) fn describe(error: &anyhow::Error, message: String) -> String {
    if error
        .downcast_ref::<DomainError>()
        .is_some_and(|e| e.code == ErrorCode::GraphUnavailable)
    {
        format!("{message}. {RESTORE_GRAPH}")
    } else {
        message
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graph_actions_match_on_diagnostic_and_error_paths() {
        let issue = issues(vec![GraphFault {
            target: "t".into(),
            state: "missing".into(),
            reason: "missing facts.db".into(),
        }])
        .pop()
        .unwrap();
        let error = anyhow::Error::new(DomainError::new(
            ErrorCode::GraphUnavailable,
            "t missing missing facts.db",
        ));
        let message = describe(&error, error.to_string());
        assert!(message.ends_with(&issue.action));
        assert!(message.contains("storage recover --apply"));
        assert_eq!(
            describe(&anyhow::anyhow!("other"), "original".into()),
            "original"
        );
    }
}
