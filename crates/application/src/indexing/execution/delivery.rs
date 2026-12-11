//! Deliver a single live row stream or stage verified unit archives.
use super::*;
use std::{collections::BTreeMap, path::Path};

pub(super) struct UnitDelivery {
    pub(super) revision: Revision,
    pub(super) updates: BTreeMap<AnalysisUnitId, UnitUpdate>,
    pub(super) additional: Vec<codeana_contracts::graph::Row>,
    pub(super) staging_context: GraphStagingContext,
}

fn use_stream(ready: usize, executing: usize, resume: bool) -> bool {
    executing == 1 && (!resume || ready == 1)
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
        checkpoint: Option<&Arc<IndexCheckpoint>>,
        cancel: &CancellationToken,
    ) -> Result<(AnalysisMode, StagedCandidate, BTreeSet<AnalysisUnitId>)> {
        let UnitDelivery {
            revision,
            mut updates,
            additional,
            staging_context,
        } = delivery;
        let mut executed = sessions
            .units
            .iter()
            .filter(|unit| {
                matches!(
                    updates[&unit.unit].kind,
                    UnitUpdateKind::Full | UnitUpdateKind::Delta
                )
            })
            .map(|unit| unit.unit.clone())
            .collect::<BTreeSet<_>>();
        let (mode, candidate) =
            if use_stream(sessions.units.len(), executed.len(), checkpoint.is_some()) {
                let unit = sessions
                    .units
                    .iter_mut()
                    .find(|unit| executed.contains(&unit.unit))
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
                self.stream_unit(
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
                .await?
            } else {
                let mut archives = vec![];
                for unit in &mut sessions.units {
                    let update = updates
                        .get_mut(&unit.unit)
                        .context("ANALYSIS_UNIT_MISSING")?;
                    if !executed.contains(&unit.unit) {
                        continue;
                    }
                    let (archive, was_executed) = self
                        .archive_unit(
                            unit,
                            update,
                            &revision,
                            expected,
                            sessions.scratch.path(),
                            checkpoint,
                            cancel,
                        )
                        .await?;
                    if !was_executed {
                        executed.remove(&update.unit);
                    }
                    archives.push(archive);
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
            };
        Ok((mode, candidate, executed))
    }

    #[allow(clippy::too_many_arguments)]
    async fn archive_unit(
        &self,
        unit: &mut RunningUnit,
        update: &mut UnitUpdate,
        revision: &Revision,
        expected: &RevisionId,
        scratch: &Path,
        checkpoint: Option<&Arc<IndexCheckpoint>>,
        cancel: &CancellationToken,
    ) -> Result<(ArchiveInput, bool)> {
        let (unit_profile, old) = self
            .unit_inputs(unit, update, revision, expected, cancel)
            .await?;
        let (worker, manifest) = unit.stream()?;
        let origin = worker.record_origin()?;
        let saved = checkpoint
            .map(|store| store.unit(&update.unit))
            .transpose()?
            .flatten();
        let was_executed = saved.is_none();
        let (header, archive) = if let Some((header, archive)) = saved {
            ensure!(
                header.mode == AnalysisMode::Full
                    && header.baseline == expected.as_str()
                    && header.manifest == manifest.id()
                    && header.profile == unit_profile
                    && header.producer == worker.context.producer,
                DomainError::new(
                    ErrorCode::IndexCheckpointMismatch,
                    "stored unit header changed; run index --full to rebuild"
                )
            );
            worker.retire_unused().await?;

            self.task.event(&Event::Progress(format!(
                "unit_checkpoint_hit {}",
                update.unit
            )))?;
            (header, archive)
        } else {
            let batch = checkpoint.filter(|_| {
                worker
                    .context
                    .capabilities
                    .iter()
                    .any(|cap| cap == codeana_worker_runtime::checkpoint::CAPABILITY)
            });
            let spool = if let Some(store) = batch {
                Some(
                    self.prepare_batch_spool(store, &update.unit, scratch, cancel)
                        .await?,
                )
            } else {
                None
            };
            let analyzing = worker.analyze(
                manifest,
                &unit_profile,
                expected,
                old.as_ref(),
                update.kind == UnitUpdateKind::Full,
                spool.as_ref().map(|dir| dir.path()),
                cancel,
            );
            let result = if let Some((store, dir)) = batch.zip(spool.as_ref()) {
                tokio::select! {
                    biased;
                    failure = self.receive_batch_checkpoints(store, &update.unit, dir.path(), cancel) => { failure?; unreachable!() },
                    result = analyzing => result?,
                }
            } else {
                analyzing.await?
            };
            unit.input.verify()?;
            if let Some(checkpoint) = checkpoint {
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
            (result.header, result.records)
        };
        record_outcome(update, &header)?;
        if was_executed {
            self.unit_result(&update.unit, update.kind)?;
        }

        unit.input.verify()?;
        Ok((
            ArchiveInput {
                origin,
                archive,
                budget: None,
            },
            was_executed,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::use_stream;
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
            assert_eq!(
                use_stream(ready, executing, resume),
                stream,
                "{ready}/{executing}/{resume}"
            );
        }
    }
}
