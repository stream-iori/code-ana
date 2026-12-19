//! Prepare once, persist with retries, release resources and notify observers.
use super::{
    Clock, Event, Submission, TaskCompletion, TaskRunner, TaskService, Trace, diagnostics, output,
    presentation,
};
use anyhow::{Result, ensure};
use codeana_config::Capture;
use codeana_model::{
    DeliveryState, DomainError, ErrorCode, Evidence, GateState, IndexCommit, MAX_FRAME, MAX_RESULT,
    Operation, Output, PublicationState, ReportState, TaskId, TaskInput, TaskResult, retained_size,
};
use std::sync::Arc;
use std::sync::atomic::Ordering;
mod retry;
impl TaskRunner {
    pub(super) async fn finish(
        runtime: Arc<TaskService>,
        execution: crate::task_execution::TaskExecution,
        submission: Submission,
        result: Result<TaskResult>,
        report_capture: Option<Capture>,
    ) {
        submission
            .job
            .accepting_cancel
            .store(false, Ordering::Release);
        let submission = Arc::new(submission);
        let prepare = submission.clone();
        let service = runtime.clone();
        let prepared = tokio::task::spawn_blocking(move || {
            prepare.job.trace.clone().sync(|| {
                Self::prepare_terminal(&service, &execution, &prepare, result, report_capture)
            })
        })
        .await;
        let decision = prepared.unwrap_or_else(|err| TerminalDecision::failure(err.into()));
        if let Some(saved) = retry::persist(decision, &runtime, &submission).await {
            saved.record_outcome(&submission);
            runtime.touch();
        }
        // Also wake watchers on drain, when startup recovery takes ownership.
        submission.job.events.send_replace(true);
        runtime.jobs.lock().unwrap().remove(&submission.id);
    }

    fn prepare_terminal(
        runtime: &TaskService,
        execution: &crate::task_execution::TaskExecution,
        submission: &Submission,
        result: Result<TaskResult>,
        report_capture: Option<Capture>,
    ) -> TerminalDecision {
        let Submission {
            id: task,
            request: req,
            job,
            periodic,
            ..
        } = submission;
        let mut result = result.unwrap_or_else(task_failure);
        // An interrupted report cannot revoke an already durable publication.
        if req.command.operation == Operation::Index
            && result.publication != PublicationState::Published
            && let Some(receipt) = match runtime.completion.committed(task) {
                Ok(None) if result.code == ErrorCode::RecoveryPending => {
                    return TerminalDecision::RecoveryPending;
                }
                Ok(verdict) => verdict,
                Err(_) => return TerminalDecision::RecoveryPending,
            }
        {
            job.trace.clone().revision(&receipt.revision).event(
                "post_publication_interrupted",
                None,
                Clock::start(),
                serde_json::json!({"cause": diagnostics::safe_id(result.code.as_str())}),
            );
            result = recovered_publication(
                &receipt,
                ErrorCode::PostPublicationInterrupted,
                result.message,
            );
        }
        let coalesce =
            *periodic && result.exit_code == 0 && result.publication == PublicationState::Unchanged;
        if !coalesce
            && let Err(error) = execution.reports.save_unpublished_report(
                task,
                req,
                report_capture.as_ref(),
                &submission.project,
                &mut result,
            )
        {
            result.report = ReportState::Pending;
            if result.exit_code == 0 {
                result.code = "REPORT_WRITE_FAILED".into();
                result.message = error.to_string();
                result.exit_code = 1;
            }
        }
        let started = Clock::sync();
        let records = match if coalesce {
            Ok(Vec::new())
        } else {
            delivery_events(req, &mut result)
        } {
            Ok(records) => records,
            Err(error) => {
                result.output.delivery.state = DeliveryState::Failed;
                result.code = "OUTPUT_FAILURE".into();
                result.message = error.to_string();
                result.exit_code = 1;
                Vec::new()
            }
        };
        job.trace.phase("delivery_encode", started);
        result.output.records.clear();
        TerminalDecision::Completed(Box::new(TerminalDelivery {
            result,
            records,
            coalesce,
        }))
    }
}
pub(crate) fn task_failure(e: anyhow::Error) -> TaskResult {
    let message = presentation::recovery::describe(&e, format!("{e:#}"));
    let domain = e.downcast_ref::<DomainError>();
    let code = domain.map(|e| e.code.as_str()).unwrap_or("FAILED");
    let mut result = TaskResult::failure(
        code,
        &message,
        if code == "CANCELLED" {
            130
        } else if matches!(code, "TIMEOUT" | "CAPTURE_TIMEOUT") {
            124
        } else {
            1
        },
    );
    result.revision_change = domain.and_then(|error| error.revision_change.as_deref().cloned());
    if matches!(result.code, ErrorCode::RevisionChanged | ErrorCode::NoIndex) {
        result.publication = PublicationState::NotRequested;
        result.output.delivery.state = DeliveryState::Failed;
    }
    result
}

struct TerminalDelivery {
    result: TaskResult,
    records: Vec<Event>,
    coalesce: bool,
}

enum TerminalDecision {
    Completed(Box<TerminalDelivery>),
    RecoveryPending,
}

impl TerminalDecision {
    fn persist(&mut self, runtime: &TaskService, submission: &Submission) -> Result<()> {
        match self {
            Self::Completed(delivery) => delivery.persist(runtime, submission),
            Self::RecoveryPending => runtime.completion.mark_pending(&submission.id),
        }
    }

    fn record_outcome(self, submission: &Submission) {
        match self {
            Self::Completed(delivery) => delivery.record_outcome(submission),
            Self::RecoveryPending => submission.job.trace.event(
                "publication_pending",
                Some("recovery"),
                Clock::start(),
                serde_json::json!({"task":submission.id.as_str()}),
            ),
        }
    }

    fn failure(error: anyhow::Error) -> Self {
        Self::Completed(Box::new(TerminalDelivery {
            result: task_failure(error),
            records: Vec::new(),
            coalesce: false,
        }))
    }
}

impl TerminalDelivery {
    fn persist(&mut self, runtime: &TaskService, submission: &Submission) -> Result<()> {
        let started = Clock::sync();
        let Submission {
            id, worktree, job, ..
        } = submission;
        job.control.after_receipt.persist(|_has_cleanup| {
            #[cfg(debug_assertions)]
            if _has_cleanup {
                codeana_storage::test_fault(
                    runtime.store.home(),
                    "checkpoint_before_task_receipt",
                )?;
            }
            if self.coalesce
                && let (Some(target), Some(manifest)) = (worktree, &self.result.manifest)
            {
                runtime.store.finish_periodic_unchanged(
                    id,
                    target,
                    &self.result.revision,
                    manifest,
                )?;
                job.trace.clone().revision(&self.result.revision).event(
                    "index_refresh_unchanged",
                    None,
                    started,
                    serde_json::json!({"worktree": target, "manifest": manifest}),
                );
            } else {
                finish_retained_task(
                    runtime.completion.as_ref(),
                    id,
                    &mut self.result,
                    &mut self.records,
                    &job.trace,
                )?;
            }
            job.trace.phase("persist_events", started);
            Ok(())
        })
    }

    fn record_outcome(self, submission: &Submission) {
        let Submission {
            job,
            request,
            worktree,
            periodic,
            ..
        } = submission;
        let result = self.result;
        let trace = job
            .trace
            .clone()
            .revision(&result.output.revision)
            .world(&request.command.world);
        job.control.phase(&trace, None);
        let outcome = match result.exit_code {
            0 => "ok",
            130 => "cancelled",
            124 => "timeout",
            _ => "failed",
        };
        let mut diagnostics = serde_json::json!({
            "exit_code": result.exit_code, "persisted": true, "publication": result.publication,
            "trigger": if *periodic {"periodic"} else {"manual"}, "worktree": worktree,
            "enumeration": result.output.evidence.enumeration, "semantic": result.output.evidence.semantic,
            "limits": result.output.evidence.limits,
        });
        if let Some(manifest) = &result.manifest {
            diagnostics["manifest"] = manifest.as_str().into();
        }
        trace.terminal(job.started, outcome, result.code.as_str(), diagnostics);
    }
}

fn finish_retained_task(
    tasks: &dyn TaskCompletion,
    task: &TaskId,
    result: &mut TaskResult,
    records: &mut Vec<Event>,
    trace: &Trace,
) -> Result<()> {
    let saved = tasks.finish(task, result, records, &Event::result(result));
    if saved
        .as_ref()
        .err()
        .is_none_or(|error| diagnostics::error_code(error) != ErrorCode::TaskReplayBudget.as_str())
    {
        return saved;
    }
    trace.event(
        "task_replay_budget",
        None,
        Clock::start(),
        serde_json::Value::Null,
    );
    result.output = Output {
        revision: result.revision.clone(),
        producer: result.producer.clone(),
        evidence: Evidence {
            reasons: vec!["task_replay_budget".into()],
            ..Default::default()
        },
        ..Default::default()
    };
    result.output.delivery.state = DeliveryState::Failed;
    result.message = "Task replay exceeded its retention budget".into();
    if result.exit_code == 0 {
        result.code = ErrorCode::TaskReplayBudget;
        result.exit_code = 1;
    }
    records.clear();
    tasks.finish(task, result, records, &Event::result(result))
}

pub(super) fn recovered_publication(
    receipt: &IndexCommit,
    code: ErrorCode,
    message: impl Into<String>,
) -> TaskResult {
    let mut result = TaskResult::failure(code.as_str(), message, 1);
    result.revision = receipt.revision.clone();
    result.output.revision.clone_from(&result.revision);
    result.producer = receipt.producer.clone();
    result.output.producer.clone_from(&result.producer);
    result.manifest = Some(receipt.manifest.clone());
    result.publication = PublicationState::Published;
    result.gate = GateState::Unknown;
    result.report = ReportState::Unknown;
    result.output.delivery.state = DeliveryState::Failed;
    result
        .output
        .evidence
        .reasons
        .push("post_publication_interruption".into());
    result
}

fn delivery_events(req: &TaskInput, result: &mut TaskResult) -> Result<Vec<Event>> {
    // Validate the initial delivery using its codec, while retaining typed
    // records so an observer can select a format without parsing stdout.
    let _ = output::render(req, result)?;
    let mut event_bytes = 0u64;
    for record in &result.output.records {
        let bytes = retained_size(record)?;
        ensure!(
            bytes + 256 <= MAX_FRAME as u64,
            DomainError::new(
                ErrorCode::RecordExceedsOutputBudget,
                "typed event exceeds RPC frame budget"
            )
        );
        event_bytes = event_bytes.saturating_add(bytes);
    }
    ensure!(
        event_bytes <= MAX_RESULT as u64,
        DomainError::new(
            ErrorCode::ExportBudget,
            "typed task events exceed observation budget"
        )
    );
    Ok(result
        .output
        .records
        .iter()
        .cloned()
        .map(|record| Event::Record(Box::new(record)))
        .collect())
}
