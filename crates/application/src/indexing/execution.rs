//! One task executor: backend policy chooses each unit, then one candidate is published.
use super::{
    CandidateOutcome, CandidatePublication, IndexTask, InstalledBlobs, PublishedIndex,
    StagedCandidate, unit_plan::UnitStagingPlan,
};
use crate::{
    Event,
    analysis_unit::{PreparedInput, RunningUnit, RunningUnits, validate_java_context},
    index_plan::IndexPlan,
    ports::{BaselineRequest, IndexService, RustBaselineReader, storage::IndexAdapter},
    timings::IndexTimings,
};
use anyhow::{Context, Result, bail, ensure};
use codeana_config::Capture;
use codeana_contracts::graph_delivery::OutputLimits;
use codeana_contracts::graph_rows::{CoverageRow, GraphRow, ProjectMetaRow};
use codeana_graph_io::records::{ArchiveInput, Archives, Origin};
use codeana_model::{
    AnalysisBackend, AnalysisHeader, AnalysisMode, AnalysisUnitId, BaselineFile, BaselineInput,
    DomainError, ErrorCode, GraphStagingContext, IndexCommand, Revision, RevisionId, SourceContext,
    SourceLanguage, TaskResult, UnitAvailability, UnitUpdate, UnitUpdateKind, digest, hash, key,
    publication_language,
};
use codeana_storage::IndexCheckpoint;
use std::{
    collections::BTreeSet,
    sync::{Arc, atomic::AtomicUsize},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

fn check_checkpoint_cancel(cancel: &CancellationToken) -> Result<()> {
    ensure!(
        !cancel.is_cancelled(),
        DomainError::new(ErrorCode::Cancelled, "")
    );
    Ok(())
}

struct StagedUnits {
    candidate: StagedCandidate,
    installed_blobs: Option<InstalledBlobs>,
    mode: AnalysisMode,
    producer: String,
    executed: BTreeSet<AnalysisUnitId>,
    analyze_ms: u64,
    checkpoint: Option<Arc<IndexCheckpoint>>,
}

impl IndexTask {
    async fn stop_running_units(&self, units: &mut crate::analysis_unit::RunningUnits) {
        if crate::analysis_unit::shutdown(units.workers_mut())
            .await
            .is_some()
        {
            self.task
                .diagnostic("worker_cleanup_warning", serde_json::Value::Null);
        }
    }

    pub(super) async fn index_units(
        &self,
        req: &IndexCommand,
        mut capture: Capture,
        plan: &IndexPlan,
        baseline: Option<&Revision>,
        checkpoint: Option<&Arc<IndexCheckpoint>>,
        cancel: &CancellationToken,
    ) -> Result<TaskResult> {
        self.task.phase("preparing_workers");
        let started = Instant::now();
        let mut timings = IndexTimings::start();
        let scratch = Arc::new(
            tempfile::Builder::new()
                .prefix("analysis-index-")
                .tempdir_in(self.index.home())?,
        );
        let mut sessions = RunningUnits {
            units: vec![],
            scratch,
        };
        let result = async {
            self.prepare_units(&capture, plan, &mut sessions, cancel)
                .await?;
            ensure!(checkpoint.is_none() || sessions.units.len() >= 2
                || sessions.units.iter().any(|unit| unit.worker().is_ok_and(|worker| worker.context.capabilities.iter().any(|cap| cap == "batch-checkpoints-v1"))),
                DomainError::new(ErrorCode::InvalidArgument, "--resume requires at least two ready analysis units or one unit with resumable batches"));
            if let Some(timings) = &mut timings {
                timings.phase("worker_context");
            }
            let Some(staged) = self
                .stage_units(
                    req,
                    &mut capture,
                    plan,
                    baseline,
                    &mut sessions,
                    checkpoint,
                    cancel,
                )
                .await?
            else {
                let old = baseline.context("unchanged index must have a published baseline")?;
                self.index.read(&old.id)?;
                let evidence = self.worktree.worktree_evidence(&old.target, &old.id)?;
                self.worktree.set_stale(&old.target, &old.id, false)?;
                self.acknowledge_units(&mut sessions, &BTreeSet::new(), &old.id)
                    .await?;
                let mut result = TaskResult::success(codeana_model::Output {
                    revision: old.id.clone(),
                    producer: old.producer.clone(),
                    evidence,
                    ..Default::default()
                });
                result.message = "Index inputs unchanged".into();
                if req.strict
                    && (!result.output.evidence.semantic || !result.output.evidence.enumeration)
                {
                    result.publication = codeana_model::PublicationState::Retained;
                    result.reject_quality();
                } else {
                    result.publication = codeana_model::PublicationState::Unchanged;
                    result.manifest = Some(old.manifest.id());
                }
                self.task
                    .diagnostic("index_unchanged", serde_json::json!({"revision": old.id}));
                return Ok(result);
            };
            self.publish_units(
                req,
                &mut capture,
                &mut sessions,
                staged,
                started,
                timings.as_mut(),
                cancel,
            )
            .await
        }
        .await;
        self.stop_running_units(&mut sessions).await;
        result
    }

    async fn prepare_units(
        &self,
        capture: &Capture,
        plan: &IndexPlan,
        sessions: &mut RunningUnits,
        cancel: &CancellationToken,
    ) -> Result<()> {
        use codeana_contracts::diagnostics::{self, Clock};
        for (index, unit) in plan
            .units
            .iter()
            .filter(|u| u.availability == UnitAvailability::Ready)
            .enumerate()
        {
            let preparing = diagnostics::detailed().then(Clock::start);
            let child = capture.unit_capture(&unit.id)?;
            let directory = sessions.scratch.path().join(format!("u{index}"));
            std::fs::create_dir(&directory)?;
            let running = RunningUnit::prepare(
                &self.workers,
                child,
                &directory,
                sessions.scratch.clone(),
                self.index.home(),
            )
            .await?;
            sessions.units.push(running);
            let running = sessions.units.last_mut().context("ANALYSIS_UNIT_MISSING")?;
            running
                .start(
                    &self.workers,
                    cancel,
                    self.task.control.deadline,
                    plan.previous_sources(&unit.id),
                    plan.baseline.as_str(),
                )
                .await?;
            validate_java_context(running, false)?;
            if let Some(started) = preparing {
                diagnostics::current().event(
                    "index_unit_prepare",
                    None,
                    started,
                    serde_json::json!({"unit": unit.id, "backend": unit.language.as_str()}),
                );
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn stage_units(
        &self,
        req: &IndexCommand,
        capture: &mut Capture,
        plan: &IndexPlan,
        baseline: Option<&Revision>,
        sessions: &mut RunningUnits,
        checkpoint: Option<&Arc<IndexCheckpoint>>,
        cancel: &CancellationToken,
    ) -> Result<Option<StagedUnits>> {
        let contexts = sessions
            .units
            .iter()
            .map(|u| u.worker().map(|w| &w.context))
            .collect::<Result<Vec<_>>>()?;
        let revision = self.unit_revision(capture, &contexts)?;
        if let Some(checkpoint) = checkpoint {
            let mut observations = capture.observations.iter().map(digest).collect::<Vec<_>>();
            observations.sort_unstable();
            checkpoint.begin(digest(&(
                &revision.project,
                &revision.checkout,
                &revision.target,
                &plan.baseline,
                &revision.manifest,
                &revision.unit_ownership,
                &revision.profile,
                &capture.index_source,
                &capture.effective.capture_digest,
                req.strict,
                observations,
            )))?;
        }
        let producer = revision.producer.clone();
        if let Some(old) = baseline
            && (old.profile != revision.profile || old.unit_ownership != revision.unit_ownership)
        {
            self.mark_stale(&revision.target, &old.id, "analysis_context")?;
        }
        let staging_context = Self::staging_context(capture);
        let staging = UnitStagingPlan::select(&revision, baseline, capture, req.full)?;
        let unchanged = staging.unchanged
            && self.worktree.verified_commit(&capture.target)
                == capture.index_source.verified_commit;
        let mut updates = staging.updates;
        let mut additional = availability_rows(capture, plan)?;
        for update in updates.values() {
            self.task.event(&Event::Progress(format!(
                "unit_update {} {}",
                update.unit,
                update.kind.as_str()
            )))?;
        }
        self.task.phase("analyzing");
        let analyzing = Instant::now();
        for unit in &mut sessions.units {
            if updates[&unit.unit].kind == UnitUpdateKind::Reuse {
                let (worker, _) = unit.stream()?;
                if worker.context.backend() == AnalysisBackend::Java {
                    worker.reuse_java().await?;
                } else {
                    worker.retire_unused().await?;
                }
                self.unit_result(&worker.context.unit, UnitUpdateKind::Reuse)?;
            }
        }
        if unchanged {
            for unit in &sessions.units {
                unit.input.verify()?;
            }
            return Ok(None);
        }
        // A selective archive needs the verified candidate's source references
        // before installation. Full archives can still install during analysis.
        let blobs = (!req.strict && revision.archive.is_full()).then(|| {
            let mut blobs = std::mem::take(&mut capture.blobs);
            let hashes = revision
                .manifest
                .files
                .iter()
                .map(|file| &file.hash)
                .collect::<BTreeSet<_>>();
            blobs.retain(|hash, _| hashes.contains(hash));
            blobs
        });
        let staging = cancel.child_token();
        let cancel = &staging;
        let stage = async {
            let mut executed: BTreeSet<_> = sessions
                .units
                .iter()
                .filter(|u| {
                    matches!(
                        updates[&u.unit].kind,
                        UnitUpdateKind::Full | UnitUpdateKind::Delta
                    )
                })
                .map(|u| u.unit.clone())
                .collect();
            let executing = executed.len();
            let stream_checkpoint = checkpoint.filter(|_| sessions.units.len() == 1);
            let (result_mode, candidate) = if executing == 1
                && (checkpoint.is_none() || stream_checkpoint.is_some())
            {
                let unit = sessions
                    .units
                    .iter_mut()
                    .find(|u| {
                        matches!(
                            updates[&u.unit].kind,
                            UnitUpdateKind::Full | UnitUpdateKind::Delta
                        )
                    })
                    .context("ANALYSIS_UNIT_MISSING")?;
                let update = &updates[&unit.unit];
                let old = if update.kind == UnitUpdateKind::Delta {
                    self.unit_baseline(unit, &plan.baseline, cancel).await?
                } else {
                    None
                };
                let unit_profile = revision
                    .unit_ownership
                    .as_ref()
                    .unwrap()
                    .units
                    .iter()
                    .find(|u| u.unit == unit.unit)
                    .context("UNIT_OWNERSHIP_REQUIRED")?
                    .semantic_profile
                    .clone();
                let spool = match stream_checkpoint {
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
                    &unit_profile,
                    old.as_ref(),
                    &plan.baseline,
                    std::mem::take(&mut additional),
                    staging_context,
                    stream_checkpoint.zip(spool.as_ref().map(|dir| dir.path())),
                    cancel,
                )
                .await?
            } else {
                let mut archives = vec![];
                for unit in &mut sessions.units {
                    let update = updates
                        .get_mut(&unit.unit)
                        .context("ANALYSIS_UNIT_MISSING")?;
                    if !matches!(update.kind, UnitUpdateKind::Full | UnitUpdateKind::Delta) {
                        continue;
                    }
                    let old = if update.kind == UnitUpdateKind::Delta {
                        self.unit_baseline(unit, &plan.baseline, cancel).await?
                    } else {
                        None
                    };
                    let unit_profile = &revision
                        .unit_ownership
                        .as_ref()
                        .unwrap()
                        .units
                        .iter()
                        .find(|u| u.unit == unit.unit)
                        .context("UNIT_OWNERSHIP_REQUIRED")?
                        .semantic_profile;
                    let (worker, manifest) = unit.stream()?;
                    let origin = worker.record_origin()?;
                    let saved = checkpoint
                        .map(|store| store.unit(&update.unit))
                        .transpose()?
                        .flatten();
                    let (header, archive) = if let Some((header, archive)) = saved {
                        ensure!(
                            header.mode == AnalysisMode::Full
                                && header.baseline == plan.baseline.as_str()
                                && header.manifest == manifest.id()
                                && header.profile == *unit_profile
                                && header.producer == worker.context.producer,
                            DomainError::new(
                                ErrorCode::IndexCheckpointMismatch,
                                "stored unit header changed; run index --full to rebuild"
                            )
                        );
                        worker.retire_unused().await?;
                        executed.remove(&update.unit);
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
                                .any(|cap| cap == "batch-checkpoints-v1")
                        });
                        let spool = if let Some(store) = batch {
                            Some(
                                self.prepare_batch_spool(
                                    store,
                                    &update.unit,
                                    sessions.scratch.path(),
                                    cancel,
                                )
                                .await?,
                            )
                        } else {
                            None
                        };
                        let analyzing = worker.analyze(
                            manifest,
                            unit_profile,
                            &plan.baseline,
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
                    if executed.contains(&update.unit) {
                        self.unit_result(&update.unit, update.kind)?;
                    }
                    archives.push(ArchiveInput {
                        origin,
                        archive,
                        budget: None,
                    });
                    unit.input.verify()?;
                }
                let store = self.index.clone().with_context(Some(staging_context));
                let expected = plan.baseline.clone();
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
            for unit in plan
                .units
                .iter()
                .filter(|u| u.availability != UnitAvailability::Ready)
            {
                self.unit_result(
                    &unit.id,
                    match unit.availability {
                        UnitAvailability::Removed => UnitUpdateKind::Removed,
                        UnitAvailability::FilesOnly => UnitUpdateKind::FilesOnly,
                        UnitAvailability::Ready => unreachable!(),
                    },
                )?;
            }
            for unit in &sessions.units {
                unit.input.verify()?;
            }
            let analyze_ms = analyzing.elapsed().as_millis() as u64;
            Ok::<_, anyhow::Error>(StagedUnits {
                candidate,
                installed_blobs: None,
                mode: result_mode,
                producer,
                executed,
                analyze_ms,
                checkpoint: checkpoint.cloned(),
            })
        };
        let Some(blobs) = blobs else {
            return Ok(Some(stage.await?));
        };
        let (mut staged, installed_blobs) = self
            .index
            .stage_with_blobs(stage, blobs, cancel, self.task.control.publication.clone())
            .await?;
        staged.installed_blobs = Some(installed_blobs);
        Ok(Some(staged))
    }

    #[allow(clippy::too_many_arguments)]
    async fn publish_units(
        &self,
        req: &IndexCommand,
        capture: &mut Capture,
        sessions: &mut RunningUnits,
        staged: StagedUnits,
        started: Instant,
        mut timings: Option<&mut IndexTimings>,
        cancel: &CancellationToken,
    ) -> Result<TaskResult> {
        let StagedUnits {
            candidate,
            installed_blobs,
            mode,
            producer,
            executed,
            analyze_ms,
            checkpoint,
        } = staged;
        if let Some(timings) = &mut timings {
            timings.phase("candidate_validated");
        }
        let worker_contexts = sessions.contexts()?;
        if let Some(checkpoint) = &checkpoint {
            checkpoint.publishing(
                &self.task.id,
                Self::checkpoint_request_identity(req, capture),
            )?;
        }
        self.task.phase("publication");
        let (revision, summary, publishing) = match self
            .publish_candidate(
                req,
                capture,
                CandidatePublication {
                    candidate,
                    installed_blobs,
                    producer: &producer,
                    progress: None,
                },
                cancel,
            )
            .await?
        {
            CandidateOutcome::Committed {
                revision,
                summary,
                started,
            } => (*revision, *summary, started),
            CandidateOutcome::Rejected(result) => return Ok(*result),
        };
        if let Some(timings) = timings {
            timings.storage(&summary.phase_ms);
            timings.phase("published");
        }
        let publish_ms = publishing.elapsed().as_millis() as u64;
        if let Some(checkpoint) = checkpoint {
            self.task.clear_checkpoint_after_receipt(checkpoint);
        } else if req.full
            && let Err(error) = self
                .index
                .discard_checkpoint(&capture.target, &capture.checkout)
        {
            crate::task_runner::warn_checkpoint_cleanup(&self.task.trace, error);
        }
        let ack = self
            .acknowledge_units(sessions, &executed, &revision.id)
            .await?;
        self.finish_index(
            capture,
            PublishedIndex {
                revision,
                result_mode: mode,
                evidence: summary.evidence.clone(),
                summary,
                ack,
                worker_contexts,
                analyze_ms,
                publish_ms,
                index_elapsed_ms: started.elapsed().as_millis() as u64,
            },
        )
        .await
    }

    async fn prepare_batch_spool(
        &self,
        store: &Arc<IndexCheckpoint>,
        unit: &AnalysisUnitId,
        scratch: &std::path::Path,
        cancel: &CancellationToken,
    ) -> Result<tempfile::TempDir> {
        let dir = tempfile::tempdir_in(scratch)?;
        let (store, unit, path, cancel) = (
            store.clone(),
            unit.clone(),
            dir.path().to_owned(),
            cancel.clone(),
        );
        tokio::task::spawn_blocking(move || {
            store.restore_batches(&unit, &path, &|| check_checkpoint_cancel(&cancel))
        })
        .await??;
        Ok(dir)
    }

    async fn receive_batch_checkpoints(
        &self,
        store: &Arc<IndexCheckpoint>,
        unit: &AnalysisUnitId,
        spool: &std::path::Path,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let mut poll = tokio::time::interval(Duration::from_millis(10));
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = cancel.cancelled() => check_checkpoint_cancel(cancel)?,
                _ = poll.tick() => (),
            }
            for entry in std::fs::read_dir(spool)? {
                let entry = entry?;
                let name = entry.file_name();
                let Some((id, event)) = name.to_str().and_then(|name| name.rsplit_once('.')) else {
                    continue;
                };
                if event == "offer" {
                    let progress = format!("batch_checkpoint_saved {unit} {id}");
                    let (store, unit, spool, id, cancel) = (
                        store.clone(),
                        unit.clone(),
                        spool.to_owned(),
                        id.to_owned(),
                        cancel.clone(),
                    );
                    tokio::task::spawn_blocking(move || {
                        store.save_batch(&unit, &spool, &id, &|| check_checkpoint_cancel(&cancel))
                    })
                    .await??;
                    self.task.event(&Event::Progress(progress))?;
                } else if event == "hit" {
                    ensure!(
                        id.len() == 64
                            && id.bytes().all(|b| b.is_ascii_hexdigit())
                            && spool.join(format!("{id}.restore")).is_file(),
                        "BATCH_CHECKPOINT_UNEXPECTED_HIT"
                    );
                    self.task.event(&Event::Progress(format!(
                        "batch_checkpoint_hit {unit} {id}"
                    )))?;
                } else {
                    continue;
                }
                std::fs::remove_file(entry.path())?;
            }
        }
    }

    async fn acknowledge_units(
        &self,
        sessions: &mut RunningUnits,
        executed: &BTreeSet<AnalysisUnitId>,
        revision: &str,
    ) -> Result<Option<String>> {
        let mut ack = None;
        for unit in &mut sessions.units {
            let was_executed = executed.contains(&unit.unit);
            let (worker, _) = unit.stream()?;
            // A non-Java reused worker has already exited and needs no Ack.
            if was_executed && let Err(error) = worker.ack(revision).await {
                ack = Some(error.to_string());
                continue;
            }
            unit.park(&self.workers, revision);
        }
        Ok(ack)
    }

    /// Explicit development fixtures use the same owner and publication boundary,
    /// but never claim a real backend receipt or a production unit ledger.
    pub(super) async fn index_fixture(
        &self,
        req: &IndexCommand,
        mut capture: Capture,
        plan: &IndexPlan,
        cancel: &CancellationToken,
    ) -> Result<TaskResult> {
        ensure!(self.workers.is_mock(), "MOCK_FIXTURES_REQUIRED");
        let started = Instant::now();
        let selected = capture.backend_capture(AnalysisBackend::Java)?;
        let input = PreparedInput::Fixture(
            self.workers
                .mock_fixtures()
                .context("MOCK_FIXTURES_REQUIRED")?
                .to_owned(),
        );
        let mut unit = RunningUnit::prepared(input, selected)?;
        let result: Result<TaskResult> = async {
            unit.start(
                &self.workers,
                cancel,
                None,
                plan.previous_sources("java"),
                &plan.baseline,
            )
            .await?;
            validate_java_context(&unit, true)?;
            let context = unit.worker()?.context.clone();
            let profile = digest(&(
                codeana_comment_search::identity(),
                codeana_graph_io::records::POLICY_VERSION,
                &unit.capture().effective.semantic_digest,
                &context.semantic_digest,
                "fixture-execution-v1",
            ));
            let mut full = req.full
                || capture.effective.config.index.mode == "full"
                || plan.baseline.is_empty();
            let old = if !full {
                let reader = self.index.read(&plan.baseline)?;
                if reader.revision().profile == profile {
                    Some(BaselineInput::Inline(
                        reader.baseline_summary_for(unit.manifest(), &unit.unit)?,
                    ))
                } else {
                    full = true;
                    None
                }
            } else {
                None
            };
            let analyzing = Instant::now();
            let (worker, manifest) = unit.stream()?;
            let origin = worker.record_origin()?;
            let mut result = worker
                .analyze(
                    manifest,
                    &profile,
                    &plan.baseline,
                    old.as_ref(),
                    full,
                    None,
                    cancel,
                )
                .await?;
            let result_mode = result.header.mode;
            let revision =
                self.revision_for_contexts(&capture, &[&context], &profile, &context.producer)?;
            result.header.manifest = revision.manifest.id();
            let store = self.index.clone();
            let expected = plan.baseline.clone();
            let cancelled = cancel.clone();
            let candidate = tokio::task::spawn_blocking(move || {
                store.stage_graph_records(
                    revision,
                    &result.header,
                    result
                        .records
                        .records()?
                        .map(|r| r.map(|row| origin.record(row))),
                    &expected,
                    || {
                        ensure!(
                            !cancelled.is_cancelled(),
                            DomainError::new(ErrorCode::Cancelled, "")
                        );
                        Ok(())
                    },
                )
            })
            .await??;
            let analyze_ms = analyzing.elapsed().as_millis() as u64;
            let (revision, summary, publishing) = match self
                .publish_candidate(
                    req,
                    &mut capture,
                    CandidatePublication {
                        candidate,
                        installed_blobs: None,
                        producer: &context.producer,
                        progress: None,
                    },
                    cancel,
                )
                .await?
            {
                CandidateOutcome::Committed {
                    revision,
                    summary,
                    started,
                } => (*revision, *summary, started),
                CandidateOutcome::Rejected(result) => return Ok(*result),
            };
            let publish_ms = publishing.elapsed().as_millis() as u64;
            let ack = worker.ack(&revision.id).await.err().map(|e| e.to_string());
            self.finish_index(
                &capture,
                PublishedIndex {
                    revision,
                    result_mode,
                    evidence: summary.evidence.clone(),
                    summary,
                    ack,
                    worker_contexts: vec![context],
                    analyze_ms,
                    publish_ms,
                    index_elapsed_ms: started.elapsed().as_millis() as u64,
                },
            )
            .await
        }
        .await;
        if let Err(error) = unit.shutdown().await {
            self.task.diagnostic("worker_cleanup_warning", serde_json::json!({
                "code": codeana_contracts::diagnostics::safe_id(codeana_contracts::diagnostics::error_code(&error))
            }));
        }
        result
    }

    fn unit_result(&self, unit: &AnalysisUnitId, kind: UnitUpdateKind) -> Result<()> {
        self.task.event(&Event::Progress(format!(
            "unit_result {unit} {}",
            kind.as_str()
        )))?;
        Ok(())
    }

    async fn unit_baseline(
        &self,
        unit: &RunningUnit,
        expected: &RevisionId,
        cancel: &CancellationToken,
    ) -> Result<Option<BaselineInput>> {
        let backend = unit.backend();
        let store = self.index.clone();
        let expected = expected.clone();
        let owner = unit.unit.clone();
        let manifest = unit.manifest().clone();
        let directory = unit
            .input
            .directories()
            .into_iter()
            .next()
            .context("UNIT_BASELINE_DIRECTORY_REQUIRED")?;
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || {
            let cancellation = || {
                ensure!(
                    !cancel.is_cancelled(),
                    DomainError::new(ErrorCode::Cancelled, "")
                );
                Ok(())
            };
            let summary = store.with_baseline(
                BaselineRequest {
                    id: &expected,

                    cancellation: &cancellation,
                },
                |reader| match backend {
                    AnalysisBackend::Java => {
                        let mut summary = reader.baseline_summary_for(&manifest, &owner)?;
                        // Java consumes `files` only as deletion owners. Controls and
                        // read-only bindings remain in the frozen input/node context,
                        // but can never authorize removal of a published source range.
                        summary
                            .files
                            .retain(|s| publication_language(s) == Some(SourceLanguage::Java));
                        Ok(summary)
                    }
                    AnalysisBackend::Rust => {
                        RustBaselineReader::rust_baseline_summary_for(reader, &owner)
                    }
                    _ => bail!("UNIT_INCREMENTAL_BASELINE_UNSUPPORTED"),
                },
            )?;
            let bytes = serde_json::to_vec(&summary)?;
            ensure!(
                bytes.len() <= 64 << 20,
                DomainError::new(ErrorCode::GraphBaselineBudget, "")
            );
            let path = directory.path().join("baseline-summary.json");
            store.write_baseline(&path, &bytes)?;
            Ok(Some(BaselineInput::File(BaselineFile {
                path,
                sha256: hash(&bytes),
                bytes: bytes.len() as u64,
            })))
        })
        .await?
    }

    #[allow(clippy::too_many_arguments)]
    async fn stream_unit(
        &self,
        unit: &mut RunningUnit,
        revision: Revision,
        updates: Vec<UnitUpdate>,
        profile: &str,
        old: Option<&BaselineInput>,
        expected: &RevisionId,
        additional: Vec<codeana_contracts::graph::Row>,
        staging_context: GraphStagingContext,
        batch: Option<(&Arc<IndexCheckpoint>, &std::path::Path)>,
        cancel: &CancellationToken,
    ) -> Result<(AnalysisMode, StagedCandidate)> {
        let owner = unit.unit.clone();
        let full = updates
            .iter()
            .find(|u| u.unit == owner)
            .context("ANALYSIS_UNIT_MISSING")?
            .kind
            == UnitUpdateKind::Full;
        let (worker, manifest) = unit.stream()?;
        let origin = worker.record_origin()?;
        let mut staging = None;
        let mut metrics = None;
        let mut payload = Some((revision, updates, origin, additional, staging_context));
        let analyzing = worker.analyze_into(
            manifest,
            profile,
            expected,
            old,
            full,
            batch.map(|(_, spool)| spool),
            cancel,
            |header| {
                let (revision, mut updates, origin, additional, staging_context) =
                    payload.take().context("DUPLICATE_CANDIDATE_STREAM_BEGIN")?;
                record_outcome(
                    updates
                        .iter_mut()
                        .find(|u| u.unit == owner)
                        .context("ANALYSIS_UNIT_MISSING")?,
                    header,
                )?;
                let (sender, records) = codeana_graph_io::stream::GraphStream::channel();
                metrics = Some(sender.metrics.clone());
                let store = self.index.clone().with_context(Some(staging_context));
                let expected = expected.clone();
                self.task.phase("candidate");
                let read_pressure = self.task.control.read_pressure.clone();
                let cancel = cancel.clone();
                staging = Some(tokio::task::spawn_blocking(move || {
                    stage_outcomes(
                        store,
                        revision,
                        updates,
                        records.map(move |r| r.map(|row| origin.record(row))).chain(
                            additional
                                .into_iter()
                                .map(|row| Ok(Origin::Host.record(row))),
                        ),
                        &expected,
                        &cancel,
                        &read_pressure,
                    )
                }));
                Ok(sender)
            },
        );
        let receipt = if let Some((store, spool)) = batch {
            tokio::select! {
                biased;
                failure = self.receive_batch_checkpoints(store, &owner, spool, cancel) => { failure?; unreachable!() },
                receipt = analyzing => receipt,
            }
        } else {
            analyzing.await
        };
        let staged = match staging {
            Some(task) => Some(task.await?),
            None => None,
        };
        if let Ok(header) = &receipt {
            self.unit_result(
                &owner,
                match header.mode {
                    AnalysisMode::Full => UnitUpdateKind::Full,
                    AnalysisMode::Delta => UnitUpdateKind::Delta,
                },
            )?;
        }
        let result = match (receipt, staged) {
            (Err(transport), Some(Err(storage)))
                if transport
                    .downcast_ref::<DomainError>()
                    .is_some_and(|e| e.code == ErrorCode::CandidateStreamClosed) =>
            {
                Err(storage)
            }
            (Err(error), _) => Err(error),
            (Ok(_), Some(candidate)) => candidate,
            (Ok(_), None) => bail!("CANDIDATE_STREAM_NOT_STARTED"),
        }?;
        if let Some(metrics) = metrics {
            self.task.diagnostic(
                "candidate_stream_metrics",
                serde_json::json!({
                    "backend": worker.context.backend().as_str(), "stream": metrics.summary(),
                }),
            );
        }
        Ok(result)
    }
}

fn record_outcome(update: &mut UnitUpdate, header: &AnalysisHeader) -> Result<()> {
    ensure!(
        matches!(update.kind, UnitUpdateKind::Full | UnitUpdateKind::Delta),
        "UNIT_UPDATE_EXECUTION_REQUIRED"
    );
    ensure!(
        update.kind != UnitUpdateKind::Full || header.mode == AnalysisMode::Full,
        "UNIT_UPDATE_FULL_REQUIRED"
    );
    update.kind = match header.mode {
        AnalysisMode::Full => UnitUpdateKind::Full,
        AnalysisMode::Delta => UnitUpdateKind::Delta,
    };
    update.replacements = if update.kind == UnitUpdateKind::Delta {
        header.replacements.clone()
    } else {
        vec![]
    };
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn stage_outcomes(
    store: IndexService<IndexAdapter>,
    revision: Revision,
    updates: Vec<UnitUpdate>,
    records: impl Iterator<Item = Result<codeana_graph_io::records::Record>>,
    expected: &str,
    cancel: &CancellationToken,
    read_pressure: &AtomicUsize,
) -> Result<(AnalysisMode, StagedCandidate)> {
    // These checkpoints belong to a private candidate. Never sleep in the
    // catalog transaction or while holding the publication lock.
    let last_yield = std::cell::Cell::new(Instant::now());
    let cancellation = || {
        ensure!(
            !cancel.is_cancelled(),
            DomainError::new(ErrorCode::Cancelled, "")
        );
        if read_pressure.load(std::sync::atomic::Ordering::Relaxed) != 0
            && last_yield.get().elapsed() >= Duration::from_millis(16)
        {
            std::thread::sleep(Duration::from_millis(1));
            last_yield.set(Instant::now());
        }
        Ok(())
    };
    // A complete replacement needs no copy of an obsolete physical schema.
    // Mixed updates retain the pinned baseline and validate each original owner.
    if updates
        .iter()
        .all(|u| !matches!(u.kind, UnitUpdateKind::Reuse | UnitUpdateKind::Delta))
    {
        let header = AnalysisHeader {
            mode: AnalysisMode::Full,
            baseline: expected.into(),
            manifest: revision.manifest.id(),
            profile: revision.profile.clone(),
            producer: revision.producer.clone(),
            replacements: vec![],
        };
        Ok((
            AnalysisMode::Full,
            store.stage_graph_records(revision, &header, records, expected, cancellation)?,
        ))
    } else {
        Ok((
            AnalysisMode::Delta,
            store.stage_unit_records(revision, updates, records, expected, cancellation)?,
        ))
    }
}

fn availability_rows(
    capture: &Capture,
    plan: &IndexPlan,
) -> Result<Vec<codeana_contracts::graph::Row>> {
    let mut rows = vec![];
    for unit in &capture.effective.input_units {
        rows.push(
            ProjectMetaRow {
                key: Some(format!("inputs.unit.{}", unit.prepared.id)),
                value: Some(serde_json::to_string(&unit.prepared)?),
            }
            .into_row(""),
        );
    }
    for unit in plan
        .units
        .iter()
        .filter(|u| u.availability == UnitAvailability::FilesOnly)
    {
        let modules = match unit.prepared_index {
            Some(index) => {
                let p = &capture.effective.input_units[index].prepared;
                if p.modules.is_empty() {
                    p.entries.clone()
                } else {
                    p.modules.clone()
                }
            }
            None => capture
                .effective
                .config
                .modules
                .iter()
                .filter(|m| crate::index_plan::language(&m.language) == Some(unit.language))
                .map(|m| m.id.clone())
                .collect(),
        };
        let source_languages = unit
            .prepared_index
            .map(|index| {
                capture.effective.input_units[index]
                    .prepared
                    .source_languages
                    .clone()
            })
            .unwrap_or_else(|| {
                if unit.language == AnalysisBackend::TypeScript {
                    codeana_config::typescript_inputs::configuration(&capture.effective.config)
                        .ok()
                        .flatten()
                        .map(|(_, languages)| languages)
                        .unwrap_or_default()
                } else {
                    SourceLanguage::lookup(unit.language.as_str())
                        .into_iter()
                        .collect()
                }
            });
        ensure!(
            !source_languages.is_empty(),
            "INPUT_SOURCE_LANGUAGES_REQUIRED"
        );
        for module in if modules.is_empty() {
            vec![unit.id.to_string()]
        } else {
            modules
        } {
            for scope in &capture.effective.config.scan.scopes {
                for language in &source_languages {
                    rows.push(
                        CoverageRow {
                            source_file: Some("*".into()),
                            module: Some(module.clone()),
                            scope: Some(scope.clone()),
                            language: Some(language.as_str().into()),
                            provider_id: Some("codeana-inputs".into()),
                            capability: Some("AGGREGATE".into()),
                            status: Some("partial".into()),
                            occurrences: Some(1),
                            groups_count: Some(1),
                            codes: Some("[\"INPUT_CONTEXT_UNAVAILABLE\"]".into()),
                            code_counts: Some("{\"INPUT_CONTEXT_UNAVAILABLE\":1}".into()),
                            details_truncated: Some(0),
                        }
                        .into_row(&key("input-availability", &[&module])),
                    );
                }
            }
        }
    }
    Ok(rows)
}
