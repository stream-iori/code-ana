//! One task executor: backend policy chooses each unit, then one candidate is published.
use super::{CandidateOutcome, CandidatePublication, IndexTask, PublishedIndex, StagedCandidate};
use crate::{
    Event,
    analysis_unit::{PreparedInput, RunningUnit, RunningUnits},
    index_plan::IndexPlan,
    java,
    ports::{BaselineRequest, IndexService, RustBaselineReader, storage::IndexAdapter},
    rust_inputs::RustInput,
    task_runner::TaskControl,
    timings::IndexTimings,
};
use anyhow::{Context, Result, bail, ensure};
use codeana_config::Capture;
use codeana_contracts::graph_rows::{CoverageRow, GraphRow, ProjectMetaRow};
use codeana_graph_io::records::{ArchiveInput, Archives, Origin};
use codeana_model::{
    AnalysisBackend, AnalysisContext, AnalysisHeader, AnalysisMode, AnalysisUnitId, BaselineFile,
    BaselineInput, DomainError, ErrorCode, GraphStagingContext, IndexCommand, Manifest, Revision,
    RevisionId, SourceContext, SourceLanguage, TaskResult, UNIT_OWNERSHIP_VERSION,
    UnitAvailability, UnitMergePlan, UnitOwnershipLedger, UnitUpdate, UnitUpdateKind, digest, hash,
    key, publication_language, retained_size,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

struct StagedUnits {
    candidate: StagedCandidate,
    mode: AnalysisMode,
    producer: String,
    executed: BTreeSet<AnalysisUnitId>,
    analyze_ms: u64,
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

    async fn prepare_java_unit(&self, captured: Capture) -> Result<java::PreparedJava> {
        self.workers
            .prepare_java(captured.backend_capture(AnalysisBackend::Java)?)
            .await
    }

    async fn prepare_analysis_unit(
        &self,
        request: crate::analysis_unit::Preparation<'_>,
    ) -> Result<crate::analysis_unit::PreparedInput> {
        use crate::analysis_unit::PreparedInput;
        self.reserve_owned_input(request.language, request.instance)?;
        Ok(match request.language {
            AnalysisBackend::TypeScript => {
                let captured = request.capture.clone();
                let directory = request.directory.to_path_buf();
                let guard = request.scratch_guard.clone();
                let host = self
                    .analysis_binding(request.language, request.instance)
                    .map(|b| b.coordinator.lock().unwrap().host(b.language))
                    .transpose()
                    .map_err(DomainError::analysis)?;
                let input = tokio::task::spawn_blocking(move || {
                    crate::typescript_inputs::prepare_inputs(
                        &captured,
                        &directory,
                        guard,
                        host.as_ref(),
                    )
                })
                .await??;
                PreparedInput::TypeScript(Box::new(input))
            }
            AnalysisBackend::Java => PreparedInput::Java(Box::new(
                self.prepare_java_unit(request.capture.clone()).await?,
            )),
            AnalysisBackend::Rust => {
                PreparedInput::Rust(Box::new(self.prepare_rust_inputs(request.capture).await?))
            }
            AnalysisBackend::Python => {
                let captured = request.capture.clone();
                let directory = request.directory.to_path_buf();
                let mode = request.python_mode;
                let input = tokio::task::spawn_blocking(move || {
                    crate::python_inputs::prepare_inputs(&captured, &directory, mode)
                })
                .await??;
                PreparedInput::Python(input, request.scratch_guard.clone())
            }
        })
    }

    fn own_unit_manifest(
        &self,
        backend: AnalysisBackend,
        instance: &str,
        manifest: &Manifest,
    ) -> Result<Manifest> {
        if let Some(binding) = self.analysis_binding(backend, instance) {
            let host = binding
                .coordinator
                .lock()
                .unwrap()
                .host(backend)
                .map_err(DomainError::analysis)?;
            codeana_contracts::json_budget::clone_with_budget(manifest, &host)
        } else {
            Ok(manifest.clone())
        }
    }

    fn reserve_owned_input(&self, language: AnalysisBackend, instance: &str) -> Result<()> {
        if let Some(binding) = self.analysis_binding(language, instance) {
            let host = binding
                .coordinator
                .lock()
                .unwrap()
                .host(language)
                .map_err(DomainError::analysis)?;
            let bytes = match language {
                AnalysisBackend::Java => std::mem::size_of::<java::PreparedJava>(),
                AnalysisBackend::Rust => std::mem::size_of::<RustInput>(),
                AnalysisBackend::Python => 0,
                AnalysisBackend::TypeScript => {
                    std::mem::size_of::<crate::typescript_inputs::TypeScriptInput>()
                }
            };
            host.charge(1, 0, bytes as u64)
                .map_err(DomainError::analysis)?;
        }
        Ok(())
    }

    pub(super) async fn index_units(
        &self,
        req: &IndexCommand,
        mut capture: Capture,
        plan: &IndexPlan,
        baseline: Option<&Revision>,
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
            if let Some(timings) = &mut timings {
                timings.phase("worker_context");
            }
            let Some(staged) = self
                .stage_units(req, &capture, plan, baseline, &mut sessions, cancel)
                .await?
            else {
                let old = baseline.context("unchanged index must have a published baseline")?;
                self.index.read(&old.id)?;
                let evidence = self.index.worktree_evidence(&old.target, &old.id)?;
                self.index.set_stale(&old.target, &old.id, false)?;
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
                    result.gate = codeana_model::GateState::Rejected;
                    result.exit_code = 3;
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
        let count = plan
            .units
            .iter()
            .filter(|u| u.availability == UnitAvailability::Ready)
            .count()
            .max(1) as u64;
        let memory = capture
            .effective
            .config
            .resources
            .index
            .worker_memory_bytes
            .unwrap_or(self.workers.memory_cap());
        ensure!(
            memory > 0 && memory <= self.workers.memory_cap(),
            DomainError::new(ErrorCode::ProjectWorkerMemoryLimit, "")
        );
        let memory = memory / count;
        ensure!(memory > 0, "WORKER_MEMORY_BUDGET");
        for (index, unit) in plan
            .units
            .iter()
            .filter(|u| u.availability == UnitAvailability::Ready)
            .enumerate()
        {
            let memory = if capture
                .effective
                .config
                .resources
                .index
                .worker_memory_bytes
                .is_none()
                && unit.language == AnalysisBackend::Rust
            {
                memory.min(codeana_model::rust::DEFAULT_WORKER_MEMORY)
            } else {
                memory
            };
            let mut child = capture.unit_capture(&unit.id)?;
            child.effective.set_worker_memory_limit(memory);
            let directory = sessions.scratch.path().join(format!("u{index}"));
            std::fs::create_dir(&directory)?;
            let input = self
                .prepare_analysis_unit(crate::analysis_unit::Preparation {
                    instance: &unit.id,
                    language: unit.language,
                    capture: &child,
                    directory: &directory,
                    scratch_guard: sessions.scratch.clone(),
                    python_mode: if unit.prepared_index.is_some() {
                        crate::python_inputs::InputMode::Prepared
                    } else {
                        crate::python_inputs::InputMode::Standard
                    },
                })
                .await?;
            let manifest = self.own_unit_manifest(
                unit.language,
                &unit.id,
                match &input {
                    PreparedInput::Rust(input) => &input.manifest,
                    _ => &child.manifest,
                },
            )?;
            sessions
                .units
                .push(RunningUnit::prepared(input, child, manifest)?);
            let running = sessions.units.last_mut().context("ANALYSIS_UNIT_MISSING")?;
            running
                .start(
                    &self.workers,
                    cancel,
                    memory,
                    self.analysis_binding(unit.language, &unit.id),
                    plan.previous_sources(&unit.id),
                    plan.baseline.as_str(),
                )
                .await?;
            validate_java_context(running, false)?;
        }
        Ok(())
    }

    async fn stage_units(
        &self,
        req: &IndexCommand,
        capture: &Capture,
        plan: &IndexPlan,
        baseline: Option<&Revision>,
        sessions: &mut RunningUnits,
        cancel: &CancellationToken,
    ) -> Result<Option<StagedUnits>> {
        let contexts = sessions
            .units
            .iter()
            .map(|u| u.worker().map(|w| &w.context))
            .collect::<Result<Vec<_>>>()?;
        let ownership = self
            .ownership(capture, &contexts)?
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
        let revision = Revision {
            unit_ownership: Some(ownership),
            id: String::new(),
            target: capture.target.clone(),
            project: capture.project.clone(),
            checkout: capture.checkout.clone(),
            manifest: capture.manifest.clone(),
            profile,
            producer: producer.clone(),
            created: 0,
        };
        let empty = Revision {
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
        if let Some(old) = baseline
            && (old.profile != revision.profile || old.unit_ownership != revision.unit_ownership)
        {
            self.mark_stale(&revision.target, &old.id, "analysis_context")?;
        }
        let before = baseline
            .filter(|r| {
                r.unit_ownership
                    .as_ref()
                    .is_some_and(|l| l.version == UNIT_OWNERSHIP_VERSION)
            })
            .unwrap_or(&empty);
        let staging_context = self.staging_context();
        let updates = UnitMergePlan::select_updates(
            before,
            &revision,
            req.full,
            &[AnalysisBackend::Java, AnalysisBackend::Rust],
            staging_context.as_ref(),
        )?;
        let unchanged = !req.full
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
        let updates = if !unchanged && !req.full && capture.effective.config.index.mode == "full" {
            UnitMergePlan::select_updates(before, &revision, true, &[], staging_context.as_ref())?
        } else {
            updates
        };
        let mut updates: BTreeMap<_, _> =
            updates.into_iter().map(|u| (u.unit.clone(), u)).collect();
        let mut additional = availability_rows(
            capture,
            plan,
            staging_context
                .as_ref()
                .and_then(GraphStagingContext::common_host),
        )?;
        for update in updates.values() {
            self.task.event(&Event::Progress(format!(
                "unit_update {} {}",
                update.unit,
                update.kind.as_str()
            )))?;
        }
        self.task.phase("analyzing");
        let analyzing = Instant::now();
        let mut disks = vec![
            crate::resources::DiskBudget::new(
                sessions.scratch.path().to_path_buf(),
                capture
                    .effective
                    .config
                    .resources
                    .index
                    .host_scratch_bytes
                    .unwrap_or(2 << 30),
                0,
                0,
                "HOST_SCRATCH_BUDGET",
            )
            .with_analysis(
                staging_context
                    .as_ref()
                    .and_then(GraphStagingContext::common_host)
                    .cloned(),
            ),
        ];
        disks.extend(sessions.units.iter().filter_map(|u| {
            u.worker()
                .ok()
                .and_then(|w| w.candidate_disk())
                .map(|disk| {
                    disk.with_analysis(
                        staging_context
                            .as_ref()
                            .and_then(|c| c.hosts.get(&u.backend()))
                            .cloned(),
                    )
                })
        }));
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
        let executed: BTreeSet<_> = sessions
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
        let (result_mode, candidate) = if executing == 1 {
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
            self.stream_unit(
                unit,
                revision,
                updates.into_values().collect(),
                &unit_profile,
                old.as_ref(),
                &plan.baseline,
                std::mem::take(&mut additional),
                disks,
                cancel,
            )
            .await?
        } else {
            let mut archives = vec![];
            let mut limits = codeana_contracts::graph_delivery::OutputLimits {
                bytes: 4,
                facts: additional.len() as u64,
            };
            for row in &additional {
                limits.bytes = limits
                    .bytes
                    .saturating_add(prost::Message::encoded_len(row) as u64 + 4);
            }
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
                let bound = worker.delivery_limits();
                limits.bytes = limits.bytes.saturating_add(bound.bytes);
                limits.facts = limits.facts.saturating_add(bound.facts);
                let result = worker
                    .analyze(
                        manifest,
                        unit_profile,
                        &plan.baseline,
                        old.as_ref(),
                        update.kind == UnitUpdateKind::Full,
                        cancel,
                    )
                    .await?;
                record_outcome(update, &result.header)?;
                self.unit_result(&update.unit, update.kind)?;
                archives.push(ArchiveInput {
                    origin: worker.record_origin()?,
                    archive: result.records,
                    budget: staging_context
                        .as_ref()
                        .and_then(|c| c.hosts.get(&unit.backend()))
                        .cloned(),
                });
                unit.input.verify()?;
            }
            let store = self.index.clone().with_context(staging_context);
            let expected = plan.baseline.clone();
            self.task.phase("candidate");
            let control = self.task.control.clone();
            tokio::task::spawn_blocking(move || {
                stage_outcomes(
                    store,
                    revision,
                    updates.into_values().collect(),
                    Archives::new(archives, additional, limits)?,
                    &expected,
                    &control,
                    &disks,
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
        Ok(Some(StagedUnits {
            candidate,
            mode: result_mode,
            producer,
            executed,
            analyze_ms,
        }))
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
            mode,
            producer,
            executed,
            analyze_ms,
        } = staged;
        let summary = self.index.summary(&candidate).clone();
        if let Some(timings) = timings.as_deref_mut() {
            timings.phase("candidate_validated");
            timings.storage(&summary.phase_ms);
        }
        let evidence = summary.evidence.clone();
        let worker_contexts = sessions.contexts()?;
        self.task.phase("publication");
        let (revision, publishing) = match self
            .publish_candidate(
                req,
                capture,
                CandidatePublication {
                    candidate,
                    producer: &producer,
                    progress: None,
                },
                cancel,
            )
            .await?
        {
            CandidateOutcome::Committed { revision, started } => (*revision, started),
            CandidateOutcome::Rejected(result) => return Ok(*result),
        };
        if let Some(timings) = timings {
            timings.phase("published");
        }
        let publish_ms = publishing.elapsed().as_millis() as u64;
        let ack = self
            .acknowledge_units(sessions, &executed, &revision.id)
            .await?;
        self.finish_index(
            capture,
            PublishedIndex {
                revision,
                result_mode: mode,
                summary,
                evidence,
                ack,
                worker_contexts,
                analyze_ms,
                publish_ms,
                index_elapsed_ms: started.elapsed().as_millis() as u64,
            },
        )
        .await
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
            // Reused receipts release their account; acknowledged workers do too.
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
        let manifest = selected.manifest.clone();
        let input = PreparedInput::Fixture(
            self.workers
                .mock_fixtures()
                .context("MOCK_FIXTURES_REQUIRED")?
                .to_owned(),
        );
        let mut unit = RunningUnit::prepared(input, selected, manifest)?;
        let result: Result<TaskResult> = async {
            let memory = capture
                .effective
                .config
                .resources
                .index
                .worker_memory_bytes
                .unwrap_or(self.workers.memory_cap());
            ensure!(
                memory > 0 && memory <= self.workers.memory_cap(),
                DomainError::new(ErrorCode::ProjectWorkerMemoryLimit, "")
            );
            unit.start(
                &self.workers,
                cancel,
                memory,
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
                        reader.baseline_summary_for(&unit.manifest, &unit.unit)?,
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
                    |_, _| Ok(()),
                )
            })
            .await??;
            let analyze_ms = analyzing.elapsed().as_millis() as u64;
            let summary = self.index.summary(&candidate).clone();
            let evidence = summary.evidence.clone();
            let (revision, publishing) = match self
                .publish_candidate(
                    req,
                    &mut capture,
                    CandidatePublication {
                        candidate,
                        producer: &context.producer,
                        progress: None,
                    },
                    cancel,
                )
                .await?
            {
                CandidateOutcome::Committed { revision, started } => (*revision, started),
                CandidateOutcome::Rejected(result) => return Ok(*result),
            };
            let publish_ms = publishing.elapsed().as_millis() as u64;
            let ack = worker.ack(&revision.id).await.err().map(|e| e.to_string());
            self.finish_index(
                &capture,
                PublishedIndex {
                    revision,
                    result_mode,
                    summary,
                    evidence,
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
        let mut context = self.staging_context();
        if let Some(context) = &mut context {
            context.hosts.retain(|language, _| *language == backend);
            context.shared_host = None;
        }
        let budget = context
            .as_ref()
            .and_then(|c| c.hosts.get(&backend).cloned());
        if let Some(budget) = &budget {
            budget
                .charge(
                    1,
                    0,
                    retained_size(&unit.manifest)?
                        .saturating_mul(3)
                        .saturating_add(4096),
                )
                .map_err(DomainError::analysis)?;
        }
        let store = self.index.clone();
        let expected = expected.clone();
        let owner = unit.unit.clone();
        let manifest = unit.manifest.clone();
        let directory = unit
            .input
            .directories()
            .into_iter()
            .next()
            .context("UNIT_BASELINE_DIRECTORY_REQUIRED")?;
        let disk = unit
            .worker()?
            .candidate_disk()
            .map(|disk| disk.with_analysis(budget.clone()));
        let host_disk = crate::resources::DiskBudget::new(
            directory.path().to_path_buf(),
            unit.capture()
                .effective
                .config
                .resources
                .index
                .host_scratch_bytes
                .unwrap_or(2 << 30),
            0,
            0,
            "HOST_SCRATCH_BUDGET",
        )
        .with_analysis(budget.clone());
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || {
            let cancellation = || {
                ensure!(
                    !cancel.is_cancelled(),
                    DomainError::new(ErrorCode::Cancelled, "")
                );
                Ok(())
            };
            let check_directory = |_: &Path, extra| {
                host_disk.check_candidate_with_extra(None, extra)?;
                if let Some(disk) = &disk {
                    disk.check_candidate_with_extra(None, extra)?;
                }
                Ok(())
            };
            let summary = store.with_baseline(
                BaselineRequest {
                    id: &expected,
                    root: directory.path(),
                    context: context.as_ref(),
                    cancellation: &cancellation,
                    check_directory: &check_directory,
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
            if let Some(budget) = budget {
                budget
                    .charge(1, 0, retained_size(&summary)?.saturating_mul(3))
                    .map_err(DomainError::analysis)?;
            }
            let bytes = serde_json::to_vec(&summary)?;
            ensure!(
                bytes.len() <= 64 << 20,
                DomainError::new(ErrorCode::GraphBaselineBudget, "")
            );
            let path = directory.path().join("baseline-summary.json");
            host_disk.check_candidate_with_extra(None, bytes.len() as u64)?;
            if let Some(disk) = &disk {
                disk.check_candidate_with_extra(None, bytes.len() as u64)?;
            }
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
        disks: Vec<crate::resources::DiskBudget>,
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
        let mut payload = Some((revision, updates, origin, additional, disks));
        let receipt = worker
            .analyze_into(manifest, profile, expected, old, full, cancel, |header| {
                let (revision, mut updates, origin, additional, disks) =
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
                let store = self.index.clone().with_context(self.staging_context());
                let expected = expected.clone();
                self.task.phase("candidate");
                let control = self.task.control.clone();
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
                        &control,
                        &disks,
                    )
                }));
                Ok(sender)
            })
            .await;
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
    control: &TaskControl,
    disks: &[crate::resources::DiskBudget],
) -> Result<(AnalysisMode, StagedCandidate)> {
    // These checkpoints belong to a private candidate. Never sleep in the
    // catalog transaction or while holding the publication lock.
    let last_yield = std::cell::Cell::new(Instant::now());
    let cancellation = || {
        ensure!(
            !control.token.is_cancelled(),
            DomainError::new(ErrorCode::Cancelled, "")
        );
        if control
            .read_pressure
            .load(std::sync::atomic::Ordering::Relaxed)
            != 0
            && last_yield.get().elapsed() >= Duration::from_millis(16)
        {
            std::thread::sleep(Duration::from_millis(1));
            last_yield.set(Instant::now());
        }
        Ok(())
    };
    let check = |path: &Path, extra: u64| {
        for disk in disks {
            disk.check_candidate_with_extra(Some(path), extra)?;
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
            store.stage_graph_records(revision, &header, records, expected, cancellation, check)?,
        ))
    } else {
        Ok((
            AnalysisMode::Delta,
            store.stage_unit_records(revision, updates, records, expected, cancellation, check)?,
        ))
    }
}

fn validate_java_context(unit: &RunningUnit, fixture: bool) -> Result<()> {
    if unit.backend() != AnalysisBackend::Java {
        return Ok(());
    }
    let worker = unit.worker()?;
    for module in &unit.capture().effective.config.modules {
        if module.language != "java" {
            continue;
        }
        let source = worker
            .context
            .java_source_version()
            .context("JAVA_CONTEXT_REQUIRED")?;
        if let Some(version) = &module.analysis.source_version {
            ensure!(
                version == "auto" || version == source,
                DomainError::new(ErrorCode::SourceVersionUnsupported, "")
            );
        }
        if fixture && let Some(toolchain) = &module.analysis.toolchain {
            ensure!(
                toolchain == "auto" || toolchain == &format!("mock-jdk{source}"),
                DomainError::new(ErrorCode::MockToolchainUnsupported, "")
            );
        }
    }
    Ok(())
}

fn availability_rows(
    capture: &Capture,
    plan: &IndexPlan,
    host: Option<&AnalysisContext>,
) -> Result<Vec<codeana_contracts::graph::Row>> {
    let mut rows = vec![];
    for unit in &capture.effective.input_units {
        if let Some(host) = host {
            host.charge(
                1,
                0,
                retained_size(&unit.prepared)?
                    .saturating_mul(3)
                    .saturating_add(512),
            )
            .map_err(DomainError::analysis)?;
        }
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
        if let Some(host) = host {
            host.charge(
                1,
                0,
                retained_size(&capture.effective.config.modules)?
                    .saturating_mul(3)
                    .saturating_add(1024),
            )
            .map_err(DomainError::analysis)?;
        }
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
                    if let Some(host) = host {
                        host.charge(1, 0, 4096 + 4 * (module.len() + scope.len()) as u64)
                            .map_err(DomainError::analysis)?;
                    }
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
