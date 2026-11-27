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
    pub unchanged: bool,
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
        force_full: bool,
    ) -> Result<Self> {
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
        Ok(Self {
            updates: updates
                .into_iter()
                .map(|update| (update.unit.clone(), update))
                .collect(),
            unchanged,
        })
    }
}
