//! Index phases own their worker/candidate handles; publication separates analysis from post-processing.
mod execution;
mod unit_plan;

use crate::reports::{
    ReportConfig, ReportDiagnostics, ReportDocument, ReportSummary, ReportTiming,
};
use crate::{
    Event,
    ports::{IndexRepository, IndexService, IndexWorktree, storage::IndexAdapter},
    reports,
    task_runner::TaskContext,
    worker_service::{SessionMode, WorkerService},
};
use anyhow::{Result, ensure};
use codeana_config::Capture;
use codeana_model::{
    AnalysisMode, ArchiveStats, BuildContext, CandidateStatistics, DomainError, ErrorCode,
    Evidence, GraphStagingContext, IndexCommand, IndexPublicationOutcome, IndexSummary,
    IndexTarget, Output, PublicationState, Record, Revision, TaskResult, now,
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Instant,
};
use tokio_util::sync::CancellationToken;
pub(super) type StagedCandidate = <IndexAdapter as IndexRepository>::Candidate;
pub(super) type InstalledBlobs = <IndexAdapter as IndexRepository>::InstalledBlobs;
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
    pub installed_blobs: Option<InstalledBlobs>,
    pub producer: &'a str,
    pub progress: Option<&'static str>,
}
pub(super) enum CandidateOutcome {
    Committed {
        revision: Box<Revision>,
        summary: Box<IndexSummary>,
        started: Instant,
    },
    Rejected(Box<TaskResult>),
}

pub(super) struct IndexTask {
    pub index: IndexService<IndexAdapter>,
    pub worktree: Arc<dyn IndexWorktree>,
    pub task: TaskContext,
    pub workers: Arc<WorkerService>,
    pub reports: reports::ReportService,
}

impl IndexTask {
    fn warn_checkpoint_cleanup(
        trace: &codeana_contracts::diagnostics::Trace,
        error: anyhow::Error,
    ) {
        trace.event(
            "index_checkpoint_cleanup",
            None,
            codeana_contracts::diagnostics::Clock::start(),
            serde_json::json!({"error": error.to_string()}),
        );
    }

    fn clear_checkpoint_after_receipt(&self, checkpoint: crate::ports::Checkpoint) {
        let trace = self.task.trace.clone();
        self.task.after_receipt(move || {
            if let Err(error) = checkpoint.clear() {
                Self::warn_checkpoint_cleanup(&trace, error);
            }
        });
    }

    fn checkpoint_request_identity(req: &IndexCommand, capture: &Capture) -> String {
        codeana_model::digest(&(
            &capture.manifest,
            &capture.index_source,
            &capture.effective.semantic_digest,
            &capture.effective.capture_digest,
            &req.expected_revision,
            req.strict,
        ))
    }

    fn mark_stale(&self, target: &str, revision: &str, evidence: &'static str) -> Result<()> {
        self.worktree.set_stale(target, revision, true)?;
        self.task.trace.clone().revision(revision).event(
            "index_input_changed",
            None,
            codeana_contracts::diagnostics::Clock::start(),
            serde_json::json!({"evidence": evidence}),
        );
        Ok(())
    }

    fn staging_context(capture: &Capture) -> GraphStagingContext {
        let blobs = capture.blobs.clone();
        let mut java_coordinates = BTreeMap::<_, BTreeSet<_>>::new();
        for view in capture.unit_views.values() {
            let Some(inputs) = view.java_inputs() else {
                continue;
            };
            let worlds = view
                .manifest
                .files
                .iter()
                .filter(|file| file.language == "java" && !file.world.is_empty())
                .map(|file| (&file.module, &file.scope, &file.world))
                .collect::<BTreeSet<_>>();
            for (module, scope, world) in worlds {
                let artifacts = inputs
                    .modules
                    .iter()
                    .find(|m| &m.id == module)
                    .and_then(|m| m.classpath.get(scope).or_else(|| m.classpath.get("MAIN")));
                for artifact in artifacts
                    .into_iter()
                    .flatten()
                    .filter(|a| !a.coordinate.is_empty())
                {
                    java_coordinates
                        .entry((
                            view.unit.to_string(),
                            world.to_string(),
                            artifact.sha256.clone(),
                        ))
                        .or_default()
                        .insert(artifact.coordinate.clone());
                }
            }
        }
        GraphStagingContext {
            java_coordinates: java_coordinates
                .into_iter()
                .filter_map(|(key, coordinates)| {
                    (coordinates.len() == 1).then(|| (key, coordinates.into_iter().next().unwrap()))
                })
                .collect(),
            source: Arc::new(move |hash, size| {
                let blob = blobs.get(hash).ok_or_else(|| {
                    DomainError::new(ErrorCode::SourceHashMismatch, "captured source missing")
                })?;
                let limit = usize::try_from(size)
                    .map_err(|_| DomainError::new(ErrorCode::SourceHashMismatch, "size"))?;
                blob.read(limit).map_err(|error| {
                    DomainError::new(ErrorCode::SourceHashMismatch, error.to_string())
                })
            }),
        }
    }
    pub(super) fn revision_for_contexts(
        &self,
        capture: &Capture,
        contexts: &[&BuildContext],
        profile: &str,
        producer: &str,
    ) -> Result<Revision> {
        Ok(Revision {
            archive: capture.archive.clone(),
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
        ensure!(
            !cancel.is_cancelled(),
            DomainError::new(ErrorCode::Cancelled, "")
        );
        if let Some(phase) = publication.progress {
            self.task
                .diagnostic("index_progress", serde_json::json!({"phase": phase}));
        }
        let started = Instant::now();
        let installed_blobs = match publication.installed_blobs {
            Some(blobs) => blobs,
            None => {
                let mut blobs = std::mem::take(&mut capture.blobs);
                publication.candidate.retain_archived_blobs(&mut blobs);
                self.index
                    .install_blobs(blobs, cancel.clone(), self.task.control.publication.clone())
                    .await?
            }
        };
        let outcome = self
            .index
            .publish(
                publication.candidate,
                self.task.id.clone(),
                installed_blobs,
                crate::ports::IndexPublication {
                    source: if self.workers.is_mock() {
                        codeana_model::IndexSource {
                            verified_commit: None,
                            ..capture.index_source.clone()
                        }
                    } else {
                        capture.index_source.clone()
                    },
                    strict: req.strict,
                },
                cancel.clone(),
                self.task.control.publication.clone(),
            )
            .await?;
        Ok(match outcome {
            IndexPublicationOutcome::Committed { revision, summary } => {
                CandidateOutcome::Committed {
                    revision,
                    summary,
                    started,
                }
            }
            IndexPublicationOutcome::Rejected(summary) => {
                let mut result = TaskResult::success(Output {
                    producer: publication.producer.into(),
                    evidence: summary.evidence.clone(),
                    ..Default::default()
                });
                result.reject_quality();
                result.publication = PublicationState::Retained;
                CandidateOutcome::Rejected(Box::new(result))
            }
        })
    }

    pub(super) async fn index(
        &self,
        req: &IndexCommand,
        c: Capture,
        cancel: &CancellationToken,
    ) -> Result<TaskResult> {
        let baseline_head = self.index.head(&IndexTarget::from(c.target.clone()))?;
        let checkpoint = if req.resume {
            ensure!(
                !self.workers.is_mock(),
                DomainError::new(
                    ErrorCode::InvalidArgument,
                    "index resume requires real analysis units"
                )
            );
            let checkpoint = self.index.checkpoint(&c.target, &c.checkout)?;
            if let Some(receipt) =
                checkpoint.committed_request(&Self::checkpoint_request_identity(req, &c))?
                && receipt.revision == baseline_head.as_str()
            {
                let evidence = self
                    .worktree
                    .worktree_evidence(&c.target, &receipt.revision)?;
                let mut result = TaskResult::success(Output {
                    revision: receipt.revision,
                    producer: receipt.producer,
                    evidence,
                    ..Default::default()
                });
                result.manifest = Some(receipt.manifest);
                result.publication = PublicationState::Published;
                result.message = "Recovered the already published index".into();
                self.clear_checkpoint_after_receipt(checkpoint);
                return Ok(result);
            }
            Some(checkpoint)
        } else {
            None
        };
        ensure!(
            req.expected_revision.is_empty() || req.expected_revision == baseline_head.as_str(),
            DomainError::new(ErrorCode::HeadConflict, "")
        );
        let baseline = (!baseline_head.is_empty())
            .then(|| self.index.baseline_metadata(&baseline_head))
            .transpose()?;
        let local_baseline = baseline.as_ref().filter(|old| old.checkout == c.checkout);
        let plan = crate::index_plan::IndexPlan::for_capture(
            &c,
            local_baseline,
            baseline_head,
            req.full,
            self.workers.is_mock(),
        )?;
        if let Some(old) = local_baseline
            && !old.manifest.same_captured_inputs(&c.manifest)
        {
            self.mark_stale(&c.target, &old.id, "captured_inputs")?;
        }
        for removed in plan.removed() {
            self.task.event(&Event::Progress(format!(
                "unit_removed {} sources={}",
                removed.unit,
                removed.sources.len()
            )))?;
        }
        let required = if self.workers.is_mock() {
            1
        } else {
            plan.units
                .iter()
                .filter(|u| u.availability == codeana_model::UnitAvailability::Ready)
                .count()
        };
        self.task.phase("waiting_for_worker_processes");
        let mut session = self
            .workers
            .session(
                SessionMode::Index(self.task.control.publication.clone()),
                required,
                cancel,
                self.task.control.deadline,
            )
            .await?;
        let result = if self.workers.is_mock() {
            self.index_fixture(req, c, &plan, &mut session).await
        } else {
            Box::pin(self.index_units(
                req,
                c,
                &plan,
                local_baseline,
                checkpoint.as_ref(),
                &mut session,
            ))
            .await
        };
        let budget = session.check_budget();
        if !matches!(&result, Ok(done) if done.publication == PublicationState::Published) {
            budget?;
        }
        result
    }
}
mod reporting;
