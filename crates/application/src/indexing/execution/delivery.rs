//! Deliver a single live row stream or stage verified unit archives.
use super::{
    AnalysisHeader, AnalysisMode, ArchiveInput, Archives, BaselineInput, Checkpoint, DeliveryPlan,
    Event, GraphStagingContext, OutputLimits, RunningUnit, RunningUnits, StagedCandidate,
    UnitOutcome, UnitOutcomes, UnitUpdate, UnitUpdateKind, check_checkpoint_cancel, mode_kind,
    record_outcome, stage_outcomes,
};
use crate::indexing::IndexTask;
use anyhow::{Context, Result, ensure};
use codeana_model::{AnalysisUnitId, DomainError, ErrorCode, Revision, RevisionId};
use std::{collections::BTreeMap, path::Path};
use tokio_util::sync::CancellationToken;

pub(super) struct UnitDelivery {
    pub(super) plan: DeliveryPlan,
    pub(super) revision: Revision,
    pub(super) updates: BTreeMap<AnalysisUnitId, UnitUpdate>,
    pub(super) additional: Vec<codeana_contracts::graph::Row>,
    pub(super) staging_context: GraphStagingContext,
}

impl IndexTask {
    async fn unit_inputs(
        &self,
        unit: &RunningUnit,
        update: &UnitUpdate,
        revision: &Revision,
        expected: &RevisionId,
        cancel: &CancellationToken,
    ) -> Result<(String, Option<BaselineInput>)> {
        let old = if update.kind == UnitUpdateKind::Delta {
            self.unit_baseline(unit, expected, cancel).await?
        } else {
            None
        };
        let profile = &revision
            .unit_ownership
            .as_ref()
            .context("UNIT_OWNERSHIP_REQUIRED")?
            .units
            .iter()
            .find(|owner| owner.unit == unit.unit)
            .context("UNIT_OWNERSHIP_REQUIRED")?
            .semantic_profile;
        Ok((profile.clone(), old))
    }

    pub(super) async fn deliver_units(
        &self,
        sessions: &mut RunningUnits,
        delivery: UnitDelivery,
        expected: &RevisionId,
        checkpoint: Option<&Checkpoint>,
        cancel: &CancellationToken,
    ) -> Result<(AnalysisMode, StagedCandidate, UnitOutcomes)> {
        let UnitDelivery {
            plan,
            revision,
            mut updates,
            additional,
            staging_context,
        } = delivery;
        let mut outcomes = UnitOutcomes::new();
        for update in updates.values() {
            let origin = match update.kind {
                UnitUpdateKind::Reuse => UnitOutcome::Reused,
                UnitUpdateKind::Removed => UnitOutcome::Removed,
                UnitUpdateKind::FilesOnly => UnitOutcome::FilesOnly,
                _ => continue,
            };
            outcomes.insert(update.unit.clone(), origin);
        }
        let (mode, candidate) = match plan {
            DeliveryPlan::Unchanged => anyhow::bail!("unchanged index cannot be staged"),
            DeliveryPlan::Stream(owner) => {
                let unit = sessions
                    .units
                    .iter_mut()
                    .find(|unit| unit.unit == owner)
                    .context("ANALYSIS_UNIT_MISSING")?;
                let (profile, old) = self
                    .unit_inputs(unit, &updates[&unit.unit], &revision, expected, cancel)
                    .await?;
                let spool = match checkpoint {
                    Some(store) => Some(
                        self.prepare_batch_spool(
                            store,
                            &unit.unit,
                            sessions.scratch.path(),
                            cancel,
                        )
                        .await?,
                    ),
                    None => None,
                };
                let (candidate, outcome) = self
                    .stream_unit(
                        unit,
                        revision,
                        updates.into_values().collect(),
                        &profile,
                        old.as_ref(),
                        expected,
                        additional,
                        staging_context,
                        checkpoint.zip(spool.as_ref().map(|dir| dir.path())),
                        cancel,
                    )
                    .await?;
                outcomes.insert(owner, outcome);
                candidate
            }
            DeliveryPlan::Archives => {
                let mut archives = vec![];
                let mut pending = Vec::new();
                for unit in &mut sessions.units {
                    let update = updates.get(&unit.unit).context("ANALYSIS_UNIT_MISSING")?;
                    if update.kind.requires_analysis() {
                        let update = updates
                            .remove(&unit.unit)
                            .context("ANALYSIS_UNIT_MISSING")?;
                        pending.push((unit, update));
                    }
                }
                let mut pending = pending.into_iter();
                let scratch = sessions.scratch.path();
                while let Some((first, mut left)) = pending.next() {
                    check_checkpoint_cancel(cancel)?;
                    let parallel = self.workers.parallel_units() == 2
                        && self
                            .task
                            .control
                            .read_pressure
                            .load(std::sync::atomic::Ordering::Relaxed)
                            == 0;
                    let group = cancel.child_token();
                    // Keep both worker state machines out of the parent future's stack frame.
                    let a = Box::pin(self.archive_unit(
                        first, &mut left, &revision, expected, scratch, checkpoint, &group,
                    ));
                    let results = if parallel && let Some((second, mut right)) = pending.next() {
                        let b = Box::pin(self.archive_unit(
                            second, &mut right, &revision, expected, scratch, checkpoint, &group,
                        ));
                        let (a, b) = join_units(a, b, &group).await?;
                        vec![(left, a), (right, b)]
                    } else {
                        let result = a.await?;
                        vec![(left, result)]
                    };
                    // Persist results in plan order, irrespective of worker completion order.
                    for (update, (archive, outcome)) in results {
                        if let Some(kind) = outcome.reported_kind() {
                            self.unit_result(&update.unit, kind)?;
                        }
                        outcomes.insert(update.unit.clone(), outcome);
                        updates.insert(update.unit.clone(), update);
                        archives.push(archive);
                    }
                }
                let store = self.index.clone().with_context(Some(staging_context));
                let expected = expected.clone();
                self.task.phase("candidate");
                let read_pressure = self.task.control.read_pressure.clone();
                let cancel = cancel.clone();
                tokio::task::spawn_blocking(move || {
                    stage_outcomes(
                        store,
                        revision,
                        updates.into_values().collect(),
                        Archives::new(archives, additional, OutputLimits::UNBOUNDED)?,
                        &expected,
                        &cancel,
                        &read_pressure,
                    )
                })
                .await??
            }
        };
        Ok((mode, candidate, outcomes))
    }

    #[allow(clippy::too_many_arguments)]
    async fn archive_unit(
        &self,
        unit: &mut RunningUnit,
        update: &mut UnitUpdate,
        revision: &Revision,
        expected: &RevisionId,
        scratch: &Path,
        checkpoint: Option<&Checkpoint>,
        cancel: &CancellationToken,
    ) -> Result<(ArchiveInput, UnitOutcome)> {
        let (unit_profile, old) = self
            .unit_inputs(unit, update, revision, expected, cancel)
            .await?;
        let (worker, manifest) = unit.stream()?;
        let origin = worker.record_origin()?;
        let saved = checkpoint
            .map(|store| store.unit(&update.unit))
            .transpose()?
            .flatten();

        let (header, archive, outcome) = if let Some((header, archive)) = saved {
            ensure!(
                header.mode == AnalysisMode::Full
                    && header.baseline == expected.as_str()
                    && header.manifest == manifest.id()
                    && header.profile == unit_profile
                    && header.producer == worker.context.producer,
                DomainError::new(
                    ErrorCode::IndexCheckpointMismatch,
                    "stored unit header changed; run index build --full to rebuild"
                )
            );
            worker.retire_unused().await?;

            self.task.event(&Event::Progress(format!(
                "unit_checkpoint_hit {}",
                update.unit
            )))?;
            (header, archive, UnitOutcome::Restored)
        } else {
            let batch = checkpoint.filter(|_| worker.supports_batches());
            let spool = if let Some(store) = batch {
                Some(
                    self.prepare_batch_spool(store, &update.unit, scratch, cancel)
                        .await?,
                )
            } else {
                None
            };
            let attempt = cancel.child_token();
            let analyzing = worker.analyze(
                crate::worker::AnalysisRequest {
                    manifest,
                    profile: &unit_profile,
                    baseline: expected,
                    old: old.as_ref(),
                    full: update.kind == UnitUpdateKind::Full,
                    checkpoint_spool: spool.as_ref().map(|dir| dir.path()),
                },
                &attempt,
            );
            let batch = batch.zip(spool.as_ref().map(|dir| dir.path()));
            let result = self
                .with_checkpoints(analyzing, batch, &update.unit, &attempt)
                .await?;
            if let Some(checkpoint) = checkpoint {
                self.verify_inputs(unit, "checkpoint").await?;
                let checkpoint = checkpoint.clone();
                let id = update.unit.clone();
                // Full publication derives its owners from the current plan.
                let header = AnalysisHeader {
                    mode: result.header.mode,
                    baseline: result.header.baseline.clone(),
                    manifest: result.header.manifest.clone(),
                    profile: result.header.profile.clone(),
                    producer: result.header.producer.clone(),
                    replacements: Vec::new(),
                };
                let records = result.records.clone();
                let cancel = cancel.clone();
                tokio::task::spawn_blocking(move || {
                    checkpoint.save_unit(&id, &header, &records, &|| {
                        ensure!(
                            !cancel.is_cancelled(),
                            DomainError::new(ErrorCode::Cancelled, "")
                        );
                        Ok(())
                    })
                })
                .await??;
                self.task.event(&Event::Progress(format!(
                    "unit_checkpoint_saved {}",
                    update.unit
                )))?;
            }
            let outcome = UnitOutcome::Analyzed(mode_kind(result.header.mode));
            (result.header, result.records, outcome)
        };
        record_outcome(update, &header)?;

        Ok((
            ArchiveInput {
                origin,
                archive,
                budget: None,
            },
            outcome,
        ))
    }
}

// Never drop a live analysis or checkpoint writer. Report the first failure after
// the other worker has observed cancellation and relinquished its resources.
async fn join_units<T>(
    left: impl Future<Output = Result<T>>,
    right: impl Future<Output = Result<T>>,
    group: &CancellationToken,
) -> Result<(T, T)> {
    tokio::pin!(left, right);
    tokio::select! {
        a = &mut left => {
            if a.is_err() { group.cancel(); }
            let b = right.await;
            Ok((a?,b?))
        }
        b = &mut right => {
            if b.is_err() { group.cancel(); }
            let a = left.await;
            let b = b?;
            Ok((a?,b))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pair_overlaps_and_returns_plan_order() {
        let barrier = tokio::sync::Barrier::new(2);
        let a = async {
            barrier.wait().await;
            tokio::task::yield_now().await;
            Ok(1)
        };
        let b = async {
            barrier.wait().await;
            Ok(2)
        };
        let token = CancellationToken::new();
        assert_eq!(join_units(a, b, &token).await.unwrap(), (1, 2));
        assert!(!token.is_cancelled());
    }

    #[tokio::test]
    async fn pair_drains_peer_and_preserves_failure() {
        for left in [true, false] {
            let group = CancellationToken::new();
            let failing = async { anyhow::bail!("first") };
            let mut drained = false;
            let peer = async {
                group.cancelled().await;
                drained = true;
                anyhow::bail!("cancelled")
            };
            let result: Result<((), ())> = if left {
                join_units(failing, peer, &group).await
            } else {
                join_units(peer, failing, &group).await
            };
            assert_eq!(result.unwrap_err().to_string(), "first");
            assert!(drained);
        }
    }
}
