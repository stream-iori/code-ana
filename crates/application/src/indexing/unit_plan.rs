//! Select updates against the frozen revision before starting row delivery.
use super::IndexTask;
use anyhow::{Context, Result};
use codeana_config::Capture;
use codeana_model::{
    AnalysisBackend, AnalysisUnitId, BuildContext, Manifest, Revision, UNIT_OWNERSHIP_VERSION,
    UnitMergePlan, UnitOwnershipLedger, UnitUpdate, UnitUpdateKind, digest,
};
use std::collections::BTreeMap;

pub(super) struct UnitStagingPlan {
    pub updates: BTreeMap<AnalysisUnitId, UnitUpdate>,
    pub delivery: DeliveryPlan,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum DeliveryPlan {
    Unchanged,
    Stream(AnalysisUnitId),
    Archives,
}

impl DeliveryPlan {
    fn select(unchanged: bool, updates: &[UnitUpdate], ready: usize, resume: bool) -> Self {
        if unchanged {
            return Self::Unchanged;
        }
        let mut active = updates
            .iter()
            .filter(|update| update.kind.requires_analysis());
        match (active.next(), active.next()) {
            (Some(only), None) if !resume || ready == 1 => Self::Stream(only.unit.clone()),
            _ => Self::Archives,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UnitOutcome {
    Analyzed(UnitUpdateKind),
    Restored,
    Reused,
    Removed,
    FilesOnly,
}
impl UnitOutcome {
    pub fn requires_ack(self) -> bool {
        matches!(self, Self::Analyzed(_))
    }
    pub fn reported_kind(self) -> Option<UnitUpdateKind> {
        match self {
            Self::Analyzed(kind) => Some(kind),
            Self::Restored => None,
            Self::Reused => Some(UnitUpdateKind::Reuse),
            Self::Removed => Some(UnitUpdateKind::Removed),
            Self::FilesOnly => Some(UnitUpdateKind::FilesOnly),
        }
    }
}

pub(super) struct ResumePlan;
impl ResumePlan {
    pub fn validate(ready: usize, batches: bool) -> Result<()> {
        anyhow::ensure!(
            ready >= 2 || (ready == 1 && batches),
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::InvalidArgument,
                "index resume requires at least two ready analysis units or one unit with resumable batches"
            )
        );
        Ok(())
    }
}

impl IndexTask {
    pub(super) fn unit_revision(
        &self,
        capture: &Capture,
        contexts: &[&BuildContext],
    ) -> Result<Revision> {
        let ownership = self
            .ownership(capture, contexts)?
            .context("UNIT_OWNERSHIP_REQUIRED")?;
        let producer = if contexts.len() == 1 {
            contexts[0].producer.clone()
        } else {
            "codeana-multi-language".into()
        };
        let profile = digest(&(
            codeana_comment_search::identity(),
            codeana_graph_io::records::POLICY_VERSION,
            "unit-execution-v1",
            &capture.effective.semantic_digest,
            ownership
                .units
                .iter()
                .map(|u| (&u.unit, &u.semantic_profile))
                .collect::<Vec<_>>(),
        ));
        Ok(Revision {
            archive: capture.archive.clone(),
            unit_ownership: Some(ownership),
            id: String::new(),
            target: capture.target.clone(),
            project: capture.project.clone(),
            checkout: capture.checkout.clone(),
            manifest: capture.manifest.clone(),
            profile,
            producer,
            created: 0,
        })
    }
}

impl UnitStagingPlan {
    pub(super) fn select(
        revision: &Revision,
        baseline: Option<&Revision>,
        capture: &Capture,
        command: &codeana_model::IndexCommand,
        verified_commit: Option<String>,
        ready: usize,
    ) -> Result<Self> {
        let force_full = command.full;
        let empty = Revision {
            archive: Default::default(),
            unit_ownership: Some(UnitOwnershipLedger::default()),
            manifest: Manifest::default(),
            id: String::new(),
            profile: String::new(),
            producer: String::new(),
            target: revision.target.clone(),
            project: revision.project.clone(),
            checkout: revision.checkout.clone(),
            created: 0,
        };
        let before = baseline
            .filter(|r| {
                r.unit_ownership
                    .as_ref()
                    .is_some_and(|l| l.version == UNIT_OWNERSHIP_VERSION)
            })
            .unwrap_or(&empty);
        let incremental = AnalysisBackend::ALL
            .into_iter()
            .filter(|backend| crate::worker::backend_spec(*backend).incremental)
            .collect::<Vec<_>>();
        let updates = UnitMergePlan::select_updates(before, revision, force_full, &incremental)?;
        let unchanged = !force_full
            && baseline.is_some_and(|old| {
                (old.manifest == revision.manifest
                    || capture.automatically_prepared
                        && old.manifest.same_captured_inputs(&revision.manifest))
                    && old.profile == revision.profile
                    && old.producer == revision.producer
                    && old.unit_ownership == revision.unit_ownership
                    && updates.iter().all(|update| {
                        matches!(
                            update.kind,
                            UnitUpdateKind::Reuse | UnitUpdateKind::FilesOnly
                        )
                    })
            });
        let updates = if !unchanged && !force_full && capture.effective.config.index.mode == "full"
        {
            UnitMergePlan::select_updates(before, revision, true, &[])?
        } else {
            updates
        };
        let delivery = DeliveryPlan::select(
            unchanged && verified_commit == capture.index_source.verified_commit,
            &updates,
            ready,
            command.resume,
        );
        Ok(Self {
            updates: updates
                .into_iter()
                .map(|update| (update.unit.clone(), update))
                .collect(),
            delivery,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn delivery_depends_on_executing_units_and_resume() {
        for (ready, executing, resume, stream) in [
            (0, 0, false, false),
            (2, 0, false, false),
            (1, 1, false, true),
            (3, 1, false, true),
            (2, 2, false, false),
            (1, 1, true, true),
            (3, 1, true, false),
            (2, 2, true, false),
        ] {
            let updates = (0..executing)
                .map(|i| UnitUpdate {
                    unit: format!("unit{i}").into(),
                    kind: UnitUpdateKind::Full,
                    replacements: vec![],
                })
                .collect::<Vec<_>>();
            assert_eq!(
                matches!(
                    DeliveryPlan::select(false, &updates, ready, resume),
                    DeliveryPlan::Stream(_)
                ),
                stream,
                "{ready}/{executing}/{resume}"
            );
        }
    }

    #[test]
    fn reuse_and_resume_do_not_imply_fresh_analysis() {
        assert_eq!(
            DeliveryPlan::select(true, &[], 2, false),
            DeliveryPlan::Unchanged
        );
        for (ready, batches, valid) in [
            (0, true, false),
            (1, false, false),
            (1, true, true),
            (2, false, true),
        ] {
            assert_eq!(ResumePlan::validate(ready, batches).is_ok(), valid);
        }
        for outcome in [
            UnitOutcome::Restored,
            UnitOutcome::Reused,
            UnitOutcome::FilesOnly,
            UnitOutcome::Removed,
        ] {
            assert!(!outcome.requires_ack());
        }
        for kind in [UnitUpdateKind::Full, UnitUpdateKind::Delta] {
            assert!(UnitOutcome::Analyzed(kind).requires_ack());
        }
    }
}
