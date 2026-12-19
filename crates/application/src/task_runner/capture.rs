//! Freeze requested inputs before queueing for execution.
use super::{CapturedWork, Clock, Submission, TaskRunner, TaskService, diagnostics, query_service};
use crate::ports::repositories::{QueryRepository, WorktreeRepository};
use anyhow::{Result, bail, ensure};
use codeana_config::Capture;
use codeana_model::{AnalysisBackend, DomainError, ErrorCode, TaskInput, project_target};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::OwnedSemaphorePermit;
use tokio_util::sync::CancellationToken;
impl TaskRunner {
    pub(super) async fn await_refresh(
        runtime: &TaskService,
        submission: &Submission,
        permit: Option<OwnedSemaphorePermit>,
    ) -> Result<OwnedSemaphorePermit> {
        let control = &submission.job.control;
        let cancel = &control.token;
        let wait = async {
            control.check()?;
            let permit = match permit {
                Some(permit) => permit,
                None => {
                    runtime
                        .scheduler
                        .refresh(submission.worktree.clone().expect("index target"), cancel)
                        .await?
                }
            };
            control.check()?;
            Ok(permit)
        };
        match tokio::time::timeout_at(control.deadline(), wait).await {
            Ok(result)
                if result
                    .as_ref()
                    .err()
                    .is_none_or(|e| diagnostics::error_code(e) != "TIMEOUT") =>
            {
                result
            }
            _ => Err(control
                .interrupt(&submission.job.trace, "awaiting_refresh")
                .into()),
        }
    }

    pub(super) async fn capture(
        runtime: &TaskService,
        submission: &Submission,
        queries: Arc<dyn QueryRepository>,
    ) -> Option<Result<CapturedWork>> {
        let req = &submission.request;
        let control = &submission.job.control;
        let cancel = &control.token;
        let is_index = submission.command.requires_analysis();
        let text = query_service::live_text(&submission.command).cloned();
        let capture = is_index || text.is_some();
        if !capture {
            return None;
        }
        let waiting = Clock::start();
        let permit =
            match tokio::time::timeout_at(control.deadline(), runtime.scheduler.capture(cancel))
                .await
            {
                Ok(Ok(permit)) => permit,
                Ok(Err(error)) => {
                    submission.job.trace.phase("capture_queue", waiting);
                    return Some(Err(error));
                }
                Err(_) => {
                    submission.job.trace.phase("capture_queue", waiting);
                    return Some(Err(control
                        .interrupt(&submission.job.trace, "capture_queue")
                        .into()));
                }
            };
        submission.job.trace.phase("capture_queue", waiting);
        let root = submission.root.clone();
        let req = req.clone();
        let store = runtime.store.clone();
        let home = store.home().to_path_buf();
        let job = submission.job.clone();
        let periodic = submission.periodic;
        let deadline = control.deadline().into_std();
        if is_index {
            job.control.phase(&job.trace, Some("capture"));
        }
        let capture = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            job.trace.clone().sync(|| {
                diagnostics::measure("capture_work", || {
                    let token = job.control.token.clone();
                    job.control.check()?;
                    if is_index {
                        codeana_storage::test_fault(&home, "before_capture")?;
                        let started = Clock::start();
                        let capture = capture_worktree(
                            store.as_ref(),
                            &root,
                            &req,
                            &token,
                            deadline,
                            periodic,
                        )?;
                        job.trace.event(
                            "index_capture_timing",
                            None,
                            started,
                            serde_json::json!({"files": capture.manifest.files.len()}),
                        );
                        if diagnostics::detailed() {
                            job.trace.event(
                                "index_capture",
                                None,
                                Clock::start(),
                                serde_json::json!({
                                    "manifest": capture.manifest.id(),
                                    "trigger": if periodic { "periodic" } else { "manual" },
                                }),
                            );
                        }
                        return Ok(CapturedWork::Index(capture));
                    }
                    let budget = job.query_budget.clone().expect("live text budget");
                    query_service::PreparedLiveText::capture(
                        queries.as_ref(),
                        &root,
                        &req,
                        text.expect("live text capture"),
                        budget,
                        crate::inputs::cancellation(&token, deadline),
                    )
                    .map(CapturedWork::Text)
                })
            })
        })
        .await
        .map_err(anyhow::Error::from)
        .and_then(|result| result);
        if submission.command.requires_analysis() {
            submission
                .job
                .control
                .phase(&submission.job.trace, Some("queued_for_analysis"));
        }
        Some(match control.check() {
            Ok(()) => capture,
            Err(_) => Err(control.interrupt(&submission.job.trace, "capture").into()),
        })
    }
}
fn capture_worktree(
    store: &dyn WorktreeRepository,
    root: &Path,
    request: &TaskInput,
    token: &CancellationToken,
    deadline: Instant,
    periodic: bool,
) -> Result<Capture> {
    let cancel = crate::inputs::cancellation(token, deadline);
    let (project, checkout) = store.project_path(&request.project)?;
    let target = project_target(&project);
    let foreign = store
        .active_checkout(&target)
        .is_some_and(|owner| owner != checkout);
    ensure!(
        !foreign || request.activate && !periodic,
        DomainError::new(
            ErrorCode::InactiveCheckout,
            "run index activate to transfer the active graph"
        )
    );
    if !request.expected_revision.is_empty() {
        ensure!(
            request.expected_revision == store.head(&target)?,
            DomainError::new(ErrorCode::HeadConflict, "")
        );
    }
    let head = store.head(&target)?;
    let options = codeana_config::CaptureOptions {
        purpose: codeana_config::CapturePurpose::Index,
        overrides: request.overrides.clone(),
        deadline_seconds: request.deadline_seconds,
    };
    let captured =
        codeana_config::capture_index(root, &options, store.home(), None, cancel.clone());
    let error = match captured {
        Ok(capture)
            if periodic
                && (codeana_config::python_inventory_changed(&capture, &cancel)
                    || capture.effective.input_units.iter().any(|unit| {
                        matches!(
                            unit.prepared.backend,
                            AnalysisBackend::Python | AnalysisBackend::TypeScript
                        ) && (unit.context.is_none()
                            || unit.prepared.reason.as_deref()
                                == Some("PYTHON_DEPENDENCY_ROOT_MISSING"))
                    })) =>
        {
            DomainError::new(
                ErrorCode::BuildInputRequired,
                "Python file inventory changed; run index build --prepare",
            )
            .into()
        }
        Ok(capture) => return Ok(capture),
        Err(error) => error,
    };
    if token.is_cancelled() {
        bail!(DomainError::new(ErrorCode::Cancelled, ""));
    }
    if Instant::now() >= deadline {
        bail!(DomainError::new(ErrorCode::Timeout, ""));
    }
    let preparation_needed = error
        .downcast_ref::<codeana_config::PreparationRequired>()
        .is_some()
        || error
            .downcast_ref::<DomainError>()
            .is_some_and(|error| error.code == ErrorCode::BuildInputRequired)
        || error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound);
    if preparation_needed && !head.is_empty() && !foreign {
        let source = store.index_source(&head)?;
        if codeana_config::inputs_changed(root, &source, &cancel)? {
            store.set_stale(&target, &head, true)?;
            diagnostics::current().revision(&head).event(
                "index_input_changed",
                None,
                Clock::start(),
                serde_json::json!({"evidence": "recorded_input_witness"}),
            );
        }
    }
    if preparation_needed && periodic {
        let prepared = diagnostics::measure("index_refresh_prepare", || {
            crate::inputs::capture_static(root, store.home(), &options, token, deadline)
        })?;
        if let Some(capture) = prepared {
            ensure!(
                !codeana_config::python_inventory_changed(&capture, &cancel),
                DomainError::new(
                    ErrorCode::BuildInputRequired,
                    "Python inventory changed during static preparation"
                )
            );
            return Ok(capture);
        }
    }
    Err(crate::inputs::preparation_error(error))
}
