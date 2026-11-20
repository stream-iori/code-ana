//! Index phases own their worker/candidate handles; publication separates analysis from post-processing.
mod execution;

use crate::reports::{
    ReportConfig, ReportDiagnostics, ReportDocument, ReportSummary, ReportTiming,
};
use crate::{
    Event,
    maintenance::MaintenanceService,
    ports::{IndexRepository, IndexService, storage::IndexAdapter},
    reports,
    task_runner::TaskContext,
    worker::AnalysisBinding,
    worker_service::WorkerService,
};
use anyhow::{Result, ensure};
use codeana_config::Capture;
use codeana_model::{
    AnalysisBackend, AnalysisContext, AnalysisCoordinator, AnalysisFailure, AnalysisMode,
    BuildContext, CandidateStatistics, DomainError, ErrorCode, Evidence, GateState,
    GraphStagingContext, IndexAccountingMode, IndexCommand, IndexSummary, IndexTarget, Output,
    PublicationState, Record, Revision, TaskResult, UNIT_OWNERSHIP_VERSION, UnitAvailability, now,
};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio_util::sync::CancellationToken;
pub(super) type StagedCandidate = <IndexAdapter as IndexRepository>::Candidate;
#[derive(Serialize)]
struct IndexReceipt<'a> {
    mode: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    analysis_mode: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    classpath_status: Option<&'a str>,
    facts: u64,
    profile: &'a str,
    producer: &'a str,
    ack_warning: Option<&'a str>,
    statistics: &'a CandidateStatistics,
}
pub(super) struct PublishedIndex {
    pub(super) revision: Revision,
    pub(super) result_mode: AnalysisMode,
    pub(super) summary: IndexSummary,
    pub(super) evidence: Evidence,
    pub(super) ack: Option<String>,
    pub(super) worker_contexts: Vec<BuildContext>,
    pub(super) analyze_ms: u64,
    pub(super) publish_ms: u64,
    pub(super) index_elapsed_ms: u64,
}
pub(super) struct CandidatePublication<'a> {
    pub candidate: StagedCandidate,
    pub producer: &'a str,
    pub progress: Option<&'static str>,
}
pub(super) enum CandidateOutcome {
    Committed {
        revision: Box<Revision>,
        started: Instant,
    },
    Rejected(Box<TaskResult>),
}

pub(super) struct IndexTask {
    pub(super) snapshot: Option<crate::history::Snapshot>,
    pub index: IndexService<IndexAdapter>,
    pub task: TaskContext,
    pub workers: Arc<WorkerService>,
    pub reports: reports::ReportService,
    pub maintenance: MaintenanceService,
}

impl IndexTask {
    fn mark_stale(&self, target: &str, revision: &str, evidence: &'static str) -> Result<()> {
        self.index.set_stale(target, revision, true)?;
        self.task.trace.clone().revision(revision).event(
            "index_input_changed",
            None,
            codeana_contracts::diagnostics::Clock::start(),
            serde_json::json!({"evidence": evidence}),
        );
        Ok(())
    }

    fn analysis_admission_report(&self) -> Option<reports::AnalysisAdmissionReport> {
        self.task.analysis.analysis_admission_report()
    }

    pub(super) fn staging_context(&self) -> Option<GraphStagingContext> {
        let sources = self.task.analysis.staging_sources.lock().unwrap().clone()?;
        let coordinator = self.task.analysis.coordinator.lock().unwrap().clone()?;
        let coordinator = coordinator.lock().unwrap();
        Some(GraphStagingContext {
            hosts: coordinator.hosts(),
            shared_host: coordinator.shared_host(),
            source: Arc::new(move |hash, size| {
                let blob = sources.get(hash).ok_or_else(|| {
                    DomainError::new(ErrorCode::SourceHashMismatch, "captured source missing")
                })?;
                let limit = usize::try_from(size)
                    .map_err(|_| DomainError::new(ErrorCode::SourceHashMismatch, "size"))?;
                blob.read(limit).map_err(|error| {
                    DomainError::new(ErrorCode::SourceHashMismatch, error.to_string())
                })
            }),
        })
    }
    pub(super) fn revision_for_contexts(
        &self,
        capture: &Capture,
        contexts: &[&BuildContext],
        profile: &str,
        producer: &str,
    ) -> Result<Revision> {
        Ok(Revision {
            unit_ownership: self.ownership(capture, contexts)?,
            id: String::new(),
            target: capture.target.clone(),
            project: capture.project.clone(),
            checkout: capture.checkout.clone(),
            manifest: capture.manifest.clone(),
            profile: profile.into(),
            producer: producer.into(),
            created: 0,
        })
    }

    /// Every execution policy passes the same quality gate and publication fence.
    pub(super) async fn publish_candidate(
        &self,
        req: &IndexCommand,
        capture: &mut Capture,
        publication: CandidatePublication<'_>,
        cancel: &CancellationToken,
    ) -> Result<CandidateOutcome> {
        let evidence = &self.index.summary(&publication.candidate).evidence;
        if req.strict && !evidence.semantic {
            let mut result = TaskResult::success(Output {
                delivery: Default::default(),
                producer: publication.producer.into(),
                evidence: evidence.clone(),
                ..Default::default()
            });
            result.gate = GateState::Rejected;
            result.publication = PublicationState::Retained;
            result.exit_code = 3;
            return Ok(CandidateOutcome::Rejected(Box::new(result)));
        }
        ensure!(
            !cancel.is_cancelled(),
            DomainError::new(ErrorCode::Cancelled, "")
        );
        if let Some(phase) = publication.progress {
            self.task
                .diagnostic("index_progress", serde_json::json!({"phase": phase}));
        }
        let started = Instant::now();
        let revision = self
            .index
            .publish(
                publication.candidate,
                self.task.id.clone(),
                std::mem::take(&mut capture.blobs),
                crate::ports::IndexPublication {
                    source: capture.index_source.clone(),
                    snapshot: self.snapshot.clone(),
                },
                cancel.clone(),
                self.task.control.publication.clone(),
            )
            .await?;
        Ok(CandidateOutcome::Committed {
            revision: Box::new(revision),
            started,
        })
    }

    pub(super) fn analysis_binding(
        &self,
        language: AnalysisBackend,
        instance: &str,
    ) -> Option<AnalysisBinding> {
        self.task
            .analysis
            .coordinator
            .lock()
            .unwrap()
            .clone()
            .map(|coordinator| AnalysisBinding {
                coordinator,
                language,
                instance: if instance.is_empty() {
                    language.as_str().into()
                } else {
                    instance.into()
                },
            })
    }

    pub(super) async fn index(
        &self,
        req: &IndexCommand,
        c: Capture,
        cancel: &CancellationToken,
    ) -> Result<TaskResult> {
        // Admit the frozen input before selecting any language or reuse path.
        // This ledger covers frozen inputs and the plan before worker accounts exist.
        if !self.workers.is_mock() {
            let user = codeana_config::load_user(self.index.home())?;
            let (mode, limits) = c
                .effective
                .config
                .resources
                .index
                .analysis
                .index_accounting(&user.resources.index.analysis)?;
            let deadline = *self.task.control.deadline.lock().unwrap();
            let budget = AnalysisContext::new(limits, deadline)?;
            *self.task.analysis.admission.lock().unwrap() = Some((mode, limits, budget.clone()));
            let admit = || -> Result<()> {
                budget.charge(1, 0, 0)?;
                for file in &c.manifest.files {
                    ensure!(
                        !cancel.is_cancelled(),
                        DomainError::new(ErrorCode::Cancelled, "")
                    );
                    budget.charge(1, 1, file.size.saturating_add(file.path.len() as u64))?;
                }
                for (hash, blob) in &c.blobs {
                    budget.charge(
                        1,
                        1,
                        (256 + hash.len() + blob.as_ref().as_os_str().as_encoded_bytes().len())
                            as u64,
                    )?;
                }
                Ok(())
            };
            if let Err(error) = admit() {
                if let Some(failure) = error.downcast_ref::<AnalysisFailure>() {
                    return Err(DomainError::analysis(failure.clone()).into());
                }
                return Err(error);
            }
            *self.task.analysis.staging_sources.lock().unwrap() = Some(Arc::new(c.blobs.clone()));
        }
        let baseline_head = self.index.head(&IndexTarget::from(c.target.clone()))?;
        ensure!(
            req.expected_revision.is_empty() || req.expected_revision == baseline_head.as_str(),
            DomainError::new(ErrorCode::HeadConflict, "")
        );
        let (baseline, _baseline_pin) = if baseline_head.is_empty() {
            (None, None)
        } else {
            let admission = self.task.analysis.admission.lock().unwrap().clone();
            let (revision, pin) = self
                .index
                .pin_baseline(&baseline_head, admission.as_ref().map(|(_, _, b)| b))?;
            (Some(revision), Some(pin))
        };
        if let Some(old) = baseline.as_ref().filter(|_| !self.workers.is_mock()) {
            match &old.unit_ownership {
                Some(ledger) if ledger.version == UNIT_OWNERSHIP_VERSION => {
                    ledger.validate(&old.manifest).map_err(anyhow::Error::msg)?
                }
                _ => ensure!(
                    req.full || c.effective.config.index.mode == "full",
                    DomainError::new(ErrorCode::UnitOwnershipRebuildRequired, "run index --full")
                ),
            }
        }
        if let Some(old) = baseline.as_ref()
            && !old.manifest.same_captured_inputs(&c.manifest)
        {
            self.mark_stale(&c.target, &old.id, "captured_inputs")?;
        }
        let mut plan = {
            let admission = self.task.analysis.admission.lock().unwrap().clone();
            crate::index_plan::IndexPlan::with_baseline(
                &c,
                baseline
                    .as_ref()
                    .and_then(|r| r.unit_ownership.as_ref())
                    .filter(|l| l.version == UNIT_OWNERSHIP_VERSION),
                admission.as_ref().map(|(_, _, budget)| budget),
            )?
        };
        plan.baseline = baseline_head;
        if self.workers.is_mock()
            && let Some(old) = &baseline
        {
            plan.fixture_sources = old.manifest.files.clone();
        }
        ensure!(
            self.workers.is_mock()
                || plan
                    .units
                    .iter()
                    .any(|u| u.availability == UnitAvailability::Ready)
                || !c.effective.input_units.is_empty()
                || baseline.is_some(),
            DomainError::new(
                ErrorCode::NoEnabledLanguage,
                "semantic indexing requires an enabled language; existing units can be removed without workers"
            )
        );
        for removed in plan.removed() {
            self.task.event(&Event::Progress(format!(
                "unit_removed {} sources={}",
                removed.unit,
                removed.sources.len()
            )))?;
        }
        if !self.workers.is_mock() {
            let participants = &plan.participants;
            let admission = self.task.analysis.admission.lock().unwrap();
            if let Some((mode, limits, budget)) = admission.as_ref()
                && (!participants.is_empty() || *mode == IndexAccountingMode::MeterOnly)
            {
                let mut coordinator = AnalysisCoordinator::with_mode(
                    self.task.id.as_str(),
                    *mode,
                    *limits,
                    budget.usage(),
                    participants,
                    *self.task.control.deadline.lock().unwrap(),
                )
                .map_err(|failure| {
                    budget.fail(failure.clone());
                    DomainError::analysis(failure)
                })?;
                plan.configure(&mut coordinator)?;
                *self.task.analysis.coordinator.lock().unwrap() =
                    Some(Arc::new(Mutex::new(coordinator)));
            }
        }
        if self.workers.is_mock() {
            return self.index_fixture(req, c, &plan, cancel).await;
        }
        self.index_units(req, c, &plan, baseline.as_ref(), cancel)
            .await
    }
    pub(super) async fn finish_index(
        &self,
        c: &Capture,
        published: PublishedIndex,
    ) -> Result<TaskResult> {
        let PublishedIndex {
            revision,
            result_mode,
            summary,
            evidence,
            ack,
            worker_contexts,
            analyze_ms,
            publish_ms,
            index_elapsed_ms,
        } = published;
        let mut t = TaskResult::success(Output {
            delivery: Default::default(),
            revision: revision.id.clone(),
            producer: revision.producer.clone(),
            evidence,
            records: vec![Record::display(&IndexReceipt {
                mode: result_mode.as_str(),
                analysis_mode: summary.analysis_mode.as_deref(),
                classpath_status: summary.classpath_status.as_deref(),
                facts: summary.fact_count,
                profile: &revision.profile,
                producer: &revision.producer,
                ack_warning: ack.as_deref(),
                statistics: &summary.statistics,
            })?],
            cursor: String::new(),
        });
        t.publication = codeana_model::PublicationState::Published;
        t.manifest = Some(revision.manifest.id());
        if c.effective.config.observability.mode != "off" {
            t.report = self.task.id.as_str().into();
            let report_summary = ReportSummary {
                analysis_mode: summary.analysis_mode.clone(),
                classpath_status: summary.classpath_status.clone(),
                facts: summary.fact_count,
                files: revision.manifest.files.len(),
                counts: summary.counts.clone(),
                evidence: t.output.evidence.clone(),
                profile: revision.profile.clone(),
                capture_digest: c.effective.capture_digest.clone(),
                statistics: summary.statistics.clone(),
                timing: ReportTiming {
                    index_elapsed_ms,
                    analyze_ms,
                    publish_ms,
                    storage_phase_ms: summary.phase_ms.clone(),
                },
                diagnostics: ReportDiagnostics {
                    total: summary.diagnostic_total,
                    rows: summary.diagnostic_rows,
                    sampled_occurrences: summary.diagnostic_sampled_occurrences,
                    omitted_rows: summary
                        .diagnostic_rows
                        .saturating_sub(summary.diagnostic_samples.len() as u64),
                    groups: summary.diagnostic_groups.clone(),
                    groups_omitted: summary.diagnostic_groups_omitted,
                    sampled: summary.diagnostic_samples.len(),
                    omitted: summary
                        .diagnostic_total
                        .saturating_sub(summary.diagnostic_sampled_occurrences),
                },
            };
            let full = matches!(
                c.effective.config.observability.mode.as_str(),
                "full" | "detailed"
            );
            let report = ReportDocument {
                analysis_resources: self.analysis_admission_report(),
                schema_version: crate::reports::REPORT_SCHEMA_VERSION,
                global: crate::reports::GlobalReport::from_capture(c, true),
                id: self.task.id.as_str().into(),
                created: now(),
                revision: revision.id.clone(),
                level: if full { "full" } else { "basic" }.into(),
                summary: report_summary,
                result: t.clone(),
                effective: ReportConfig {
                    config_digest: c.effective.config_digest.clone(),
                    origins: BTreeMap::new(),
                },
                contexts: worker_contexts,
                diagnostics: vec![],
            };
            let saved = self
                .reports
                .save_published(report, revision.project.clone())
                .await?;
            match saved {
                Ok(()) => t.report = self.task.id.as_str().into(),
                Err(e) => {
                    t.report = "pending".into();
                    t.message = format!("Report persistence pending: {e}");
                    t.code = "REPORT_WRITE_FAILED".into();
                    t.exit_code = 1;
                }
            }
        }
        if let Err(e) = self
            .maintenance
            .after_publish(revision.project.clone())
            .await?
        {
            t.message = format!("Published; GC pending: {e}");
        }
        Ok(t)
    }
}
