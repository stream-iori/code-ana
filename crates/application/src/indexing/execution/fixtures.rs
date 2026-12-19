use super::{
    BaselineInput, CandidateOutcome, CandidatePublication, IndexPlan, PreparedInput,
    PublishedIndex, RunningUnit, WorkerSession, validate_java_context,
};
use crate::indexing::IndexTask;
use anyhow::{Context, Result, ensure};
use codeana_config::Capture;
use codeana_model::{
    AnalysisBackend, DomainError, ErrorCode, IndexCommand, SourceContext, TaskResult, digest,
};
use std::time::Instant;

impl IndexTask {
    /// Explicit development fixtures use the same owner and publication boundary,
    /// but never claim a real backend receipt or a production unit ledger.
    pub(in crate::indexing) async fn index_fixture(
        &self,
        req: &IndexCommand,
        mut capture: Capture,
        plan: &IndexPlan,
        workers: &mut WorkerSession<'_>,
    ) -> Result<TaskResult> {
        let token = workers.token();
        let cancel = &token;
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
            unit.start(workers, plan.previous_sources("java"), &plan.baseline)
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
                    crate::worker::AnalysisRequest {
                        manifest,
                        profile: &profile,
                        baseline: &plan.baseline,
                        old: old.as_ref(),
                        full,
                        checkpoint_spool: None,
                    },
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
}
