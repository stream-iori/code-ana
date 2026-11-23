//! Task lifetime owns cancellation, execution and terminal persistence.
use super::*;
use codeana_contracts::diagnostics::{self, Clock, Trace};
use scheduler::{Admission, QueryClass};
#[derive(Default)]
pub(super) struct TaskControl {
    pub(super) token: CancellationToken,
    pub(super) deadline: Option<Instant>,
    pub(super) publication: Arc<PublicationFence>,
    index_phase: Mutex<Option<(&'static str, Clock)>>,
    pub(super) read_pressure: Arc<AtomicUsize>,
}
impl TaskControl {
    pub(super) fn cancel(&self) {
        let _ = self.publication.check();
        self.publication.cancel();
        self.token.cancel();
    }
    fn deadline(&self) -> tokio::time::Instant {
        tokio::time::Instant::from_std(self.deadline.expect("accepted task has a deadline"))
    }
    fn check(&self) -> Result<()> {
        self.publication.check()?;
        ensure!(
            !self.token.is_cancelled(),
            DomainError::new(ErrorCode::Cancelled, "")
        );
        Ok(())
    }
    fn interrupt(&self, trace: &Trace, phase: &'static str) -> DomainError {
        self.cancel();
        let error = self.publication.check().err().unwrap_or_else(|| {
            let code = if tokio::time::Instant::now() >= self.deadline() {
                ErrorCode::Timeout
            } else {
                ErrorCode::Cancelled
            };
            DomainError::new(code, "")
        });
        if error.code == ErrorCode::Timeout {
            let phase = if phase == "execute" {
                self.index_phase
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map_or(phase, |(name, _)| *name)
            } else {
                phase
            };
            trace.event(
                "task_deadline",
                Some(phase),
                Clock::start(),
                serde_json::Value::Null,
            );
        }
        error
    }
    fn phase(&self, trace: &Trace, next: Option<&'static str>) {
        let mut phase = self.index_phase.lock().unwrap();
        let ended = phase.take().map(|(name, clock)| (name, clock.stop()));
        *phase = next.map(|name| (name, Clock::start()));
        drop(phase);
        if let Some((name, clock)) = ended {
            trace.phase(name, clock);
        }
    }
}
struct Submission {
    id: TaskId,
    root: PathBuf,
    periodic: bool,
    project: String,
    worktree: Option<String>,
    request: Request,
    command: TaskCommand,
    job: Arc<Job>,
    admission: Admission,
    _activity: Activity,
}

enum Registration {
    Skipped(&'static str, String),
    Existing(TaskId),
    New(Box<Submission>),
}

pub(super) struct TaskRunner;
impl TaskRunner {
    pub(super) async fn submit(
        runtime: Arc<TaskService>,
        execution: crate::task_execution::TaskExecution,
        req: Request,
        periodic: bool,
    ) -> Result<Option<String>> {
        let started = Clock::start();
        ensure!(
            req.deadline_seconds <= MAX_TASK_DEADLINE_SECONDS,
            DomainError::new(ErrorCode::DeadlineBudget, "")
        );
        let deadline = Instant::now() + task_duration(&req);
        let operation = req.operation.to_string();
        let current = diagnostics::current();
        let trace = if current.trace_id.is_some() {
            current
                .operation(&operation)
                .request(req.request_id.as_str())
        } else {
            Trace::incoming(None, &operation, req.request_id.as_str())
        };
        let activity = if periodic {
            None
        } else {
            runtime.begin_activity()
        };
        let registration = runtime.scheduler.admit_submission()?;
        let submit = runtime.clone();
        let history = execution.history.clone();
        let binding = trace.clone();
        let registered = tokio::task::spawn_blocking(move || {
            let _registration = registration;
            binding.clone().sync(|| {
                Self::register(
                    &submit,
                    history.restore_request(&req)?,
                    binding,
                    started,
                    activity,
                    periodic,
                    deadline,
                )
            })
        })
        .await??;
        let submission = match registered {
            Registration::Skipped(reason, worktree) => {
                trace.event(
                    "index_refresh_skipped",
                    None,
                    started,
                    serde_json::json!({"reason": reason, "worktree": worktree}),
                );
                return Ok(None);
            }
            Registration::Existing(id) => {
                if diagnostics::detailed() {
                    trace.task(id.as_str()).event(
                        "task_reused",
                        None,
                        started,
                        serde_json::Value::Null,
                    );
                }
                return Ok(Some(id.into()));
            }
            Registration::New(submission) => *submission,
        };
        let id = submission.id.to_string();
        submission.job.trace.phase("admission", started);
        if periodic {
            submission.job.trace.event(
                "index_refresh_submitted",
                None,
                started,
                serde_json::json!({"worktree": submission.worktree}),
            );
        }
        if diagnostics::detailed() {
            submission
                .job
                .trace
                .event("request_start", None, started, serde_json::Value::Null);
        }
        let worktree = submission.request.operation == Operation::Index;
        let refresh = worktree
            .then(|| runtime.scheduler.try_refresh(&submission.request.project))
            .flatten();
        let eager = !worktree
            || refresh.is_some()
                && Self::retired(&runtime, &submission).is_ok_and(|retired| !retired);
        // The runner owns eager capture even if its Submit RPC disconnects.
        let (accepted, ready) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (_refresh, capture) = if eager {
                let capture = Self::capture(&runtime, &submission).await;
                let _ = accepted.send(());
                (refresh, capture)
            } else {
                let _ = accepted.send(());
                match Self::await_refresh(&runtime, &submission, refresh).await {
                    Ok(permit) => (Some(permit), Self::capture(&runtime, &submission).await),
                    Err(error) => (None, Some(Err(error))),
                }
            };
            *submission.job.disconnected.lock().unwrap() = Instant::now();
            submission.job.submitting.store(false, Ordering::SeqCst);
            let result = submission
                .job
                .trace
                .clone()
                .scope(Self::run(&runtime, &execution, &submission, capture))
                .await;
            let (result, report_capture) = result;
            let finalizer = runtime.clone();
            let job = submission.job.clone();
            let id = submission.id.clone();
            if let Err(error) = tokio::task::spawn_blocking(move || {
                submission.job.trace.clone().sync(|| {
                    Self::finish(&finalizer, &execution, submission, result, report_capture)
                })
            })
            .await
            {
                job.control.phase(&job.trace, None);
                job.trace.terminal(
                    job.started,
                    "failed",
                    "TASK_FINALIZATION_FAILED",
                    serde_json::json!({"panic": error.is_panic()}),
                );
                job.events.send_replace(true);
                runtime.jobs.lock().unwrap().remove(&id);
            }
        });
        let _ = ready.await;
        Ok(Some(id))
    }

    fn register(
        runtime: &Arc<TaskService>,
        mut req: Request,
        trace: Trace,
        started: Clock,
        activity: Option<Activity>,
        periodic: bool,
        deadline: Instant,
    ) -> Result<Registration> {
        if periodic {
            let path = project_path(Path::new(&req.project))?;
            let normalized = path
                .to_str()
                .context(DomainError::new(ErrorCode::NonUtf8Project, ""))?;
            let Some((project, checkout)) = runtime.store.known_project_path(normalized)? else {
                return Ok(Registration::Skipped(
                    "unindexed",
                    key("worktree_path", &[normalized]),
                ));
            };
            let target = worktree_target(&project, &checkout);
            if runtime.store.head(&target)?.is_empty() {
                return Ok(Registration::Skipped("unindexed", target));
            }
            if runtime.store.has_retired_index(&target)? {
                return Ok(Registration::Skipped("retired_pending", target));
            }
        }
        runtime.touch();
        ensure!(
            !req.request_id.is_empty(),
            codeana_model::DomainError::new(codeana_model::ErrorCode::RequestIdRequired, "")
        );
        let (root, project) = bind_request(runtime, &mut req)?;
        let worktree = (req.operation == Operation::Index)
            .then(|| {
                let (_, checkout) = runtime.store.project_path(&req.project)?;
                Ok::<_, anyhow::Error>(worktree_target(&project, &checkout))
            })
            .transpose()?;
        let admission = runtime.submissions.lock().unwrap();
        if periodic
            && let Some(target) = &worktree
            && runtime.store.head(target)?.is_empty()
        {
            return Ok(Registration::Skipped("unindexed", target.clone()));
        }
        if periodic
            && runtime
                .jobs
                .lock()
                .unwrap()
                .values()
                .any(|job| job.refresh_root.as_ref() == Some(&root))
        {
            return Ok(Registration::Skipped(
                "refresh_in_progress",
                worktree
                    .clone()
                    .expect("periodic refresh targets a worktree"),
            ));
        }
        if let Some(id) = runtime.tasks.find(&req)? {
            return Ok(Registration::Existing(id));
        }
        let activity = if periodic {
            runtime.begin_activity()
        } else {
            activity
        };
        let activity = activity.ok_or_else(|| DomainError::new(ErrorCode::DaemonDraining, ""))?;
        let command = TaskCommand::try_from(&req)?;
        let queue_permit = match runtime.scheduler.admit(&command, QueryClass::of(&req)) {
            Ok(permit) => permit,
            Err(error) => {
                if let Some(id) = runtime.tasks.find(&req)? {
                    return Ok(Registration::Existing(id));
                }
                return Err(error);
            }
        };
        let query_budget = if req.operation == Operation::SearchText
            && req.revision.is_empty()
            && req.cursor.is_empty()
        {
            Some(ResourceBudget::new(codeana_config::query_limits(
                &root,
                &runtime.store.home,
            )?))
        } else {
            None
        };
        let id = TaskId::from(new_id("task"));
        ensure!(
            Instant::now() < deadline,
            DomainError::new(ErrorCode::Timeout, "admission")
        );
        let (id, new) = runtime.tasks.register(&id, &req)?;
        if !new {
            return Ok(Registration::Existing(id));
        }
        let is_index = command.requires_analysis();
        let publication = Arc::new(PublicationFence::default());
        publication.tighten_deadline(deadline);
        let job = Arc::new(Job {
            refresh_root: (req.operation == Operation::Index).then(|| root.clone()),
            analysis: Arc::new(AnalysisTaskState::default()),
            query_budget,
            trace: trace.task(id.as_str()).project(&project),
            started,
            events: tokio::sync::watch::Sender::new(false),
            control: Arc::new(TaskControl {
                token: runtime.work_cancel.child_token(),
                publication,
                deadline: Some(deadline),
                index_phase: Mutex::new(is_index.then(|| ("awaiting_capture", Clock::start()))),
                read_pressure: runtime.scheduler.read_pressure(),
            }),
            submitting: AtomicBool::new(true),
            watchers: AtomicUsize::new(0),
            detached: req.background,
            disconnected: Mutex::new(Instant::now()),
        });
        runtime.jobs.lock().unwrap().insert(id.clone(), job.clone());
        if job.control.token.is_cancelled() {
            job.control.cancel();
        }
        drop(admission);
        Ok(Registration::New(Box::new(Submission {
            id,
            root,
            periodic,
            project,
            worktree,
            request: req,
            command,
            job,
            admission: queue_permit,
            _activity: activity,
        })))
    }

    fn retired(runtime: &TaskService, submission: &Submission) -> Result<bool> {
        runtime.store.has_retired_index(
            submission
                .worktree
                .as_deref()
                .expect("worktree refresh target"),
        )
    }

    async fn await_refresh(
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
                        .refresh(submission.request.project.clone(), cancel)
                        .await?
                }
            };
            while Self::retired(runtime, submission)? {
                tokio::select! {
                    _ = cancel.cancelled() => return Err(DomainError::new(ErrorCode::Cancelled, "").into()),
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                }
            }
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

    async fn capture(runtime: &TaskService, submission: &Submission) -> Option<Result<Capture>> {
        let req = &submission.request;
        let control = &submission.job.control;
        let cancel = &control.token;
        let capture = matches!(req.operation, Operation::Index | Operation::Snapshot)
            || req.operation == Operation::SearchText
                && req.revision.is_empty()
                && req.cursor.is_empty();
        if !capture || (!req.target.is_empty() && req.target != "WORKTREE") {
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
        let home = store.home.clone();
        let job = submission.job.clone();
        let periodic = submission.periodic;
        let deadline = control.deadline().into_std();
        if submission.command.requires_analysis() {
            job.control.phase(&job.trace, Some("capture"));
        }
        let capture = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            job.trace.clone().sync(|| {
                diagnostics::measure("capture_work", || {
                    codeana_storage::test_fault(&home, "before_capture")?;
                    let token = job.control.token.clone();
                    job.control.check()?;
                    if req.operation == Operation::Index {
                        let capture =
                            capture_worktree(&store, &root, &req, &token, deadline, periodic)?;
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
                        return Ok(capture);
                    }
                    codeana_config::capture_controlled(
                        &root,
                        &req,
                        job.query_budget.as_ref(),
                        crate::inputs::cancellation(&token, deadline),
                    )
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
    fn finish(
        runtime: &TaskService,
        execution: &crate::task_execution::TaskExecution,
        submission: Submission,
        result: Result<TaskResult>,
        report_capture: Option<Capture>,
    ) {
        let Submission {
            id: task,
            request: req,
            periodic,
            worktree,
            job,
            admission: _admission,
            _activity,
            ..
        } = submission;
        let mut result = result.unwrap_or_else(task_failure);
        // An interrupted report cannot revoke an already durable publication.
        if matches!(req.operation, Operation::Index | Operation::Snapshot)
            && result.publication != PublicationState::Published
            && let Ok(Some(revision)) = runtime.tasks.committed(&task)
            && let Ok(metadata) = runtime.store.revision_metadata(&revision)
        {
            job.trace.clone().revision(&metadata.id).event(
                "post_publication_interrupted",
                None,
                Clock::start(),
                serde_json::json!({"cause": diagnostics::safe_id(result.code.as_str())}),
            );
            result = recovered_publication(
                &metadata,
                ErrorCode::PostPublicationInterrupted,
                result.message,
            );
        }
        let coalesce =
            periodic && result.exit_code == 0 && result.publication == PublicationState::Unchanged;
        if !coalesce
            && let Err(error) = execution.reports.save_unpublished_report(
                &task,
                &req,
                report_capture.as_ref(),
                job.analysis.analysis_admission_report(),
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
            delivery_events(&req, &mut result)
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
        let started = Clock::sync();
        result.output.records.clear();
        let persisted =
            if coalesce && let (Some(worktree), Some(manifest)) = (&worktree, &result.manifest) {
                runtime
                    .store
                    .finish_periodic_unchanged(&task, worktree, &result.revision, manifest)
                    .inspect(|()| {
                        job.trace.clone().revision(&result.revision).event(
                            "index_refresh_unchanged",
                            None,
                            started,
                            serde_json::json!({"worktree": worktree, "manifest": manifest}),
                        );
                    })
            } else {
                finish_retained_task(
                    runtime.tasks.as_ref(),
                    &task,
                    &mut result,
                    &records,
                    &job.trace,
                )
            };
        job.trace.phase("persist_events", started);
        job.events.send_replace(true);
        let trace = job
            .trace
            .clone()
            .revision(&result.output.revision)
            .world(&req.world);
        job.control.phase(&trace, None);
        let (outcome, code) = if let Err(error) = &persisted {
            eprintln!("task persistence failed: {task}: {error}");
            ("failed", "TASK_PERSISTENCE_FAILED")
        } else {
            (
                match result.exit_code {
                    0 => "ok",
                    130 => "cancelled",
                    124 => "timeout",
                    _ => "failed",
                },
                result.code.as_str(),
            )
        };
        let mut diagnostics = serde_json::json!({
            "exit_code": result.exit_code,
            "persisted": persisted.is_ok(), "publication": result.publication,
            "trigger": if periodic {"periodic"} else {"manual"},
            "worktree": worktree,
            "enumeration": result.output.evidence.enumeration, "semantic": result.output.evidence.semantic,
            "limits": result.output.evidence.limits,
        });
        if let Some(manifest) = &result.manifest {
            diagnostics["manifest"] = manifest.as_str().into();
        }
        trace.terminal(job.started, outcome, code, diagnostics);
        job.analysis.staging_sources.lock().unwrap().take();
        runtime.jobs.lock().unwrap().remove(&task);
        runtime.touch();
    }

    async fn run(
        runtime: &Arc<TaskService>,
        execution: &crate::task_execution::TaskExecution,
        submission: &Submission,
        capture: Option<Result<Capture>>,
    ) -> (Result<TaskResult>, Option<Capture>) {
        let report_capture = capture
            .as_ref()
            .and_then(|capture| capture.as_ref().ok())
            .cloned();
        let result = Self::execute(runtime, execution, submission, capture).await;
        (result, report_capture)
    }

    async fn execute(
        runtime: &Arc<TaskService>,
        execution: &crate::task_execution::TaskExecution,
        submission: &Submission,
        capture: Option<Result<Capture>>,
    ) -> Result<TaskResult> {
        let Submission {
            id,
            request: req,
            command,
            project,
            job,
            ..
        } = submission;
        runtime.tasks.event(id, &Event::Progress("queued".into()))?;
        job.events.send_replace(false);
        let lock_key = if matches!(req.operation, Operation::Index | Operation::Snapshot) {
            capture
                .as_ref()
                .and_then(|r| r.as_ref().ok())
                .map(|c| c.target.clone())
                .unwrap_or_else(|| project.clone())
        } else {
            project.clone()
        };
        let queued = Clock::start();
        let work = async {
            job.control.check()?;
            let _analysis = if command.requires_analysis() {
                Some(
                    runtime
                        .scheduler
                        .analysis(project.clone(), &job.control.token)
                        .await?,
                )
            } else {
                None
            };
            let _permits = runtime
                .scheduler
                .execute(command, lock_key, QueryClass::of(req), &job.control.token)
                .await?;
            job.control.check()?;
            job.trace.phase("queue", queued);
            runtime
                .tasks
                .running(id, &Event::Progress("running".into()))?;
            job.events.send_replace(false);
            let mut result = if let Some(budget) = &job.query_budget
                && budget.exhausted()
            {
                execution
                    .history
                    .resource_page(req, project, None, budget)?
            } else {
                let capture = capture.transpose()?;
                match req.operation {
                    Operation::Index => {
                        execution
                            .index(
                                TaskContext::new(id.clone(), job, runtime.tasks.clone()),
                                &IndexCommand::from(req),
                                capture.context(codeana_model::DomainError::new(
                                    codeana_model::ErrorCode::CaptureRequired,
                                    "",
                                ))?,
                                None,
                                &job.control.token,
                            )
                            .await?
                    }
                    Operation::Snapshot => {
                        execution
                            .snapshot(
                                TaskContext::new(id.clone(), job, runtime.tasks.clone()),
                                req,
                                capture,
                                &job.control.token,
                            )
                            .await?
                    }
                    Operation::SearchText if req.revision.is_empty() && req.cursor.is_empty() => {
                        let c = capture.context(codeana_model::DomainError::new(
                            codeana_model::ErrorCode::CaptureRequired,
                            "",
                        ))?;
                        let request = req.clone();
                        let history = execution.history.clone();
                        let cancellation = job.control.token.clone();
                        let budget = job
                            .query_budget
                            .clone()
                            .expect("active text capture owns a root budget");
                        tokio::task::spawn_blocking(move || {
                            ensure!(
                                !cancellation.is_cancelled(),
                                codeana_model::DomainError::new(
                                    codeana_model::ErrorCode::Cancelled,
                                    ""
                                )
                            );
                            execute_live_text(&history, &request, c, &budget, &cancellation)
                        })
                        .await??
                    }
                    _ => {
                        let request = req.clone();
                        let runtime = runtime.clone();
                        let operations = execution.operations.clone();
                        let cancellation = job.control.token.clone();
                        let trace = job.trace.clone();
                        let blocking = Clock::start();
                        tokio::task::spawn_blocking(move || {
                            trace.phase("blocking_wait", blocking);
                            timings::source_scope(trace, || {
                                operations.execute(&request, &cancellation, runtime.active())
                            })
                        })
                        .await??
                    }
                }
            };
            enforce_strict(req, &mut result);
            Ok::<_, anyhow::Error>(result)
        };
        tokio::pin!(work);
        let reason = tokio::select! {
            biased;
            result = &mut work => return result,
            _ = tokio::time::sleep_until(job.control.deadline()) => job.control.interrupt(&job.trace, "execute"),
            _ = job.control.token.cancelled() => job.control.interrupt(&job.trace, "execute"),
        };
        if let Some((_, _, budget)) = job.analysis.admission.lock().unwrap().as_ref() {
            budget.cancel();
        }
        if let Some(coordinator) = job.analysis.coordinator.lock().unwrap().as_ref() {
            coordinator.lock().unwrap().cancel();
        }
        // Never detach a storage operation. The future retains its permits until all
        // blocking operations and any in-flight catalog commit have actually finished.
        let outcome = work.await;
        match outcome {
            Ok(result) if result.publication == PublicationState::Published => Ok(result),
            _ => Err(reason.into()),
        }
    }
}

fn bind_request(runtime: &TaskService, req: &mut Request) -> Result<(PathBuf, String)> {
    ensure!(
        req.deadline_seconds <= MAX_TASK_DEADLINE_SECONDS,
        codeana_model::DomainError::new(codeana_model::ErrorCode::DeadlineBudget, "")
    );
    ensure!(
        req.max_output_bytes <= 8 * 1024 * 1024,
        codeana_model::DomainError::new(
            codeana_model::ErrorCode::OutputBudget,
            "maximum 8 MiB".to_string()
        )
    );
    input_contract::validate(req)?;
    codeana_query::preflight(req)?;
    let root = project_path(Path::new(&req.project))?;
    let path = root
        .to_str()
        .context(DomainError::new(ErrorCode::NonUtf8Project, ""))?;
    // Registered queries bind to the same worktree identity as the published
    // graph. Index submissions revalidate the identity against the filesystem.
    let query = codeana_query::OPERATIONS.contains(&req.operation.as_str());
    let registered = runtime.store.known_project_path(path)?;
    let (project, _) = match registered {
        Some(identity) if query || !root.exists() => identity,
        previous if root.exists() => {
            let identity = codeana_config::identity(&root);
            if previous.as_ref() != Some(&identity) {
                runtime
                    .store
                    .register_project(path, &identity.0, &identity.1)?;
            }
            identity
        }
        _ => return Err(DomainError::new(ErrorCode::ProjectNotRegistered, "").into()),
    };
    req.project = path.into();
    Ok((root, project))
}

pub(super) fn task_failure(e: anyhow::Error) -> TaskResult {
    let message = format!("{e:#}");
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

fn finish_retained_task(
    tasks: &dyn TaskRepository,
    task: &TaskId,
    result: &mut TaskResult,
    records: &[Event],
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
    tasks.finish(task, result, &[], &Event::result(result))
}

fn recovered_publication(
    revision: &Revision,
    code: ErrorCode,
    message: impl Into<String>,
) -> TaskResult {
    let mut result = TaskResult::failure(code.as_str(), message, 1);
    result.revision = revision.id.clone();
    result.output.revision.clone_from(&result.revision);
    result.producer = revision.producer.clone();
    result.output.producer.clone_from(&result.producer);
    result.manifest = Some(revision.manifest.id());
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

fn enforce_strict(req: &Request, result: &mut TaskResult) {
    if req.strict && (!result.output.evidence.semantic || !result.output.evidence.enumeration) {
        result.gate = codeana_model::GateState::Rejected;
        result.exit_code = 3;
        if result.code.as_str().is_empty() {
            result.code = "QUALITY_GATE_REJECTED".into();
            result.message = "Result does not satisfy --strict analysis requirements".into();
        }
    }
}

fn execute_live_text(
    history: &history::HistoryService,
    req: &Request,
    c: Capture,
    budget: &ResourceBudget,
    cancel: &CancellationToken,
) -> Result<TaskResult> {
    let profile = digest(&(
        c.effective.capture_digest.clone(),
        &c.effective.config.search.text.include,
    ));
    let reader = FilesReader(Revision {
        unit_ownership: None,
        id: key("worktree_text", &[&c.manifest.id(), &profile]),
        target: c.target,
        project: c.project.clone(),
        checkout: c.checkout,
        manifest: c.manifest,
        profile,
        producer: "rust-text-v1".into(),
        created: now(),
    });
    let reader = BudgetedSource {
        inner: &reader,
        budget,
    };
    history.text_page(
        req,
        &reader,
        &|s| {
            ensure!(
                !cancel.is_cancelled(),
                codeana_model::DomainError::new(codeana_model::ErrorCode::Cancelled, "")
            );
            c.blobs
                .get(&s.hash)
                .context(codeana_model::DomainError::new(
                    codeana_model::ErrorCode::CaptureBlobMissing,
                    "",
                ))?
                .read(MAX_FRAME)
        },
        cancel,
        false,
    )
}

pub(super) async fn direct_query(
    runtime: &Arc<TaskService>,
    execution: &crate::task_execution::TaskExecution,
    req: Request,
    cancel: CancellationToken,
) -> Result<crate::DirectQuery> {
    ensure!(
        !req.background && codeana_query::OPERATIONS.contains(&req.operation.as_str()),
        DomainError::new(ErrorCode::UnsupportedOperation, "foreground query required")
    );
    ensure!(
        req.deadline_seconds <= MAX_TASK_DEADLINE_SECONDS,
        DomainError::new(ErrorCode::DeadlineBudget, "")
    );
    let started = Clock::start();
    let deadline = tokio::time::Instant::now() + task_duration(&req);
    let mut trace = diagnostics::current();
    if trace.trace_id.is_none() {
        trace = Trace::incoming(None, &req.operation.to_string(), req.request_id.as_str());
    }
    let _activity = runtime
        .begin_activity()
        .ok_or_else(|| DomainError::new(ErrorCode::DaemonDraining, ""))?;
    let command = TaskCommand::try_from(&req)?;
    let class = QueryClass::of(&req);
    let _admission = runtime.scheduler.admit(&command, class)?;
    let prepare = runtime.clone();
    let history = execution.history.clone();
    let binding_trace = trace.clone();
    let (request, root, project) = tokio::task::spawn_blocking(move || {
        binding_trace.sync(|| {
            let mut request = history.restore_request(&req)?;
            let (root, project) = bind_request(&prepare, &mut request)?;
            Ok::<_, anyhow::Error>((request, root, project))
        })
    })
    .await??;
    let trace = trace.project(&project);
    trace.phase("admission", started);
    if diagnostics::detailed() {
        trace.event("request_start", None, started, serde_json::Value::Null);
    }
    let work = async {
        let queued = Clock::start();
        let _permit = runtime.scheduler.query(class, &cancel).await?;
        trace.phase("queue", queued);
        let operations = execution.operations.clone();
        let history = execution.history.clone();
        let active = runtime.active();
        let worker_request = request.clone();
        let check = cancel.clone();
        let worker_trace = trace.clone();
        let home = runtime.store.home.clone();
        let live_text = request.operation == Operation::SearchText
            && request.revision.is_empty()
            && request.cursor.is_empty();
        let capture_permit = if live_text {
            Some(runtime.scheduler.capture(&cancel).await?)
        } else {
            None
        };
        let blocking = Clock::start();
        let mut result = tokio::task::spawn_blocking(move || {
            worker_trace.phase("blocking_wait", blocking);
            timings::source_scope(worker_trace, || {
                if let Some(_capture_permit) = capture_permit {
                    let budget = ResourceBudget::new(codeana_config::query_limits(&root, &home)?);
                    let token = check.clone();
                    let capture = diagnostics::measure("capture_work", || {
                        codeana_storage::test_fault(&home, "before_capture")?;
                        codeana_config::capture_controlled(
                            &root,
                            &worker_request,
                            Some(&budget),
                            Arc::new(move || token.is_cancelled()),
                        )
                    });
                    return match capture {
                        Ok(capture) => {
                            execute_live_text(&history, &worker_request, capture, &budget, &check)
                        }
                        Err(_error) if budget.exhausted() => {
                            history.resource_page(&worker_request, &project, None, &budget)
                        }
                        Err(error) => Err(error),
                    };
                }
                operations.execute(&worker_request, &check, active)
            })
        })
        .await??;
        enforce_strict(&request, &mut result);
        Ok::<_, anyhow::Error>(result)
    };
    tokio::pin!(work);
    let mut result = tokio::select! {
        biased;
        result = &mut work => result,
        _ = tokio::time::sleep_until(deadline) => {
            cancel.cancel();
            let _ = work.await;
            Err(DomainError::new(ErrorCode::Timeout, "").into())
        }
        _ = cancel.cancelled() => {
            let _ = work.await;
            Err(DomainError::new(ErrorCode::Cancelled, "").into())
        }
    }
    .unwrap_or_else(task_failure);
    let world = request.world.clone();
    let output_request = request.clone();
    let encoding_trace = trace.clone();
    let (result, records) = tokio::task::spawn_blocking(move || {
        let encoding = Clock::sync();
        let records = delivery_events(&output_request, &mut result)?;
        encoding_trace.phase("delivery_encode", encoding);
        Ok::<_, anyhow::Error>((result, records))
    })
    .await??;
    let outcome = match result.exit_code {
        0 => "ok",
        124 => "timeout",
        130 => "cancelled",
        _ => "failed",
    };
    trace.clone().revision(&result.output.revision).world(&world).event(
        "request_end", None, started, serde_json::json!({
            "outcome": outcome, "code": diagnostics::safe_id(result.code.as_str()),
            "result": {"transport":"direct", "exit_code":result.exit_code,
                "limits":result.output.evidence.limits,"enumeration":result.output.evidence.enumeration},
        })
    );
    Ok(crate::DirectQuery {
        result,
        records,
        _activity,
        _admission,
    })
}

fn capture_worktree(
    store: &Store,
    root: &Path,
    request: &Request,
    token: &CancellationToken,
    deadline: Instant,
    periodic: bool,
) -> Result<Capture> {
    let cancel = crate::inputs::cancellation(token, deadline);
    let (project, checkout) = store.project_path(&request.project)?;
    let target = worktree_target(&project, &checkout);
    let head = store.head(&target)?;
    let captured = codeana_config::capture_controlled(root, request, None, cancel.clone());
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
                "Python file inventory changed; run index --prepare",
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
    if preparation_needed && !head.is_empty() {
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
            crate::inputs::capture_static(root, request, token, deadline, false)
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

fn task_duration(req: &Request) -> Duration {
    Duration::from_secs(if req.deadline_seconds == 0 {
        120
    } else {
        req.deadline_seconds
    })
}

fn delivery_events(req: &Request, result: &mut TaskResult) -> Result<Vec<Event>> {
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

impl AnalysisTaskState {
    pub(super) fn analysis_admission_report(
        &self,
    ) -> Option<crate::reports::AnalysisAdmissionReport> {
        let ledger = self.admission.lock().unwrap();
        ledger.as_ref().map(|(mode, limits, context)| {
            let coordinator = self
                .coordinator
                .lock()
                .unwrap()
                .as_ref()
                .map(|c| c.lock().unwrap().snapshot());
            let has_worker_usage = coordinator.as_ref().is_some_and(|c| {
                c.languages
                    .iter()
                    .any(|l| l.workers.iter().any(|w| w.usage.is_some()))
            });
            crate::reports::AnalysisAdmissionReport {
                mode: *mode,
                coverage: if has_worker_usage {
                    "input_admission_and_worker_usage"
                } else {
                    "input_admission_only"
                }
                .into(),
                limits: *limits,
                usage: coordinator
                    .as_ref()
                    .map(|c| c.known_usage.clone())
                    .unwrap_or_else(|| context.usage()),
                coordinator,
            }
        })
    }
}

#[derive(Default)]
pub(super) struct AnalysisTaskState {
    pub staging_sources: Mutex<Option<Arc<BTreeMap<String, codeana_config::CapturedBlob>>>>,
    pub coordinator: Mutex<Option<Arc<Mutex<AnalysisCoordinator>>>>,
    pub admission: Mutex<Option<(IndexAccountingMode, AnalysisLimits, AnalysisContext)>>,
}
/// Only this task's resources and publication control; no job registry or scheduler.
pub(super) struct TaskContext {
    pub id: TaskId,
    pub analysis: Arc<AnalysisTaskState>,
    pub control: Arc<TaskControl>,
    pub(super) trace: Trace,
    events: Arc<dyn TaskRepository>,
    updates: tokio::sync::watch::Sender<bool>,
}
impl TaskContext {
    pub(super) fn diagnostic(&self, event: &'static str, data: serde_json::Value) {
        self.trace.event(event, None, Clock::start(), data);
    }
    pub(super) fn new(id: TaskId, job: &Job, events: Arc<dyn TaskRepository>) -> Self {
        Self {
            id,
            analysis: job.analysis.clone(),
            control: job.control.clone(),
            trace: job.trace.clone(),
            events,
            updates: job.events.clone(),
        }
    }
    pub(super) fn event(&self, event: &Event) -> Result<u64> {
        let seq = self.events.event(&self.id, event)?;
        self.updates.send_replace(false);
        Ok(seq)
    }
    pub(super) fn phase(&self, phase: &'static str) {
        self.control.phase(&self.trace, Some(phase));
    }
}

pub(super) struct TaskService {
    store: Store,
    tasks: Arc<dyn TaskRepository>,
    jobs: Mutex<BTreeMap<TaskId, Arc<Job>>>,
    submissions: Mutex<()>,
    pub(super) scheduler: scheduler::Scheduler,
    pub(super) history_limits: ResourceLimits,
    lifecycle: Arc<Mutex<Lifecycle>>,
    work_cancel: CancellationToken,
    shutdown: CancellationToken,
    idle_seconds: u64,
}
impl TaskService {
    pub(super) fn new(store: Store, user: &codeana_config::UserConfig) -> Result<Arc<Self>> {
        Ok(Arc::new(Self {
            tasks: Arc::new(store.clone()),
            store,
            jobs: Mutex::default(),
            submissions: Mutex::default(),
            scheduler: scheduler::Scheduler::new(
                user.limits.max_workers.unwrap_or(1),
                user.limits.max_query_tasks.unwrap_or(2),
            ),
            history_limits: codeana_config::user_query_limits(user)?,
            lifecycle: Arc::new(Mutex::new(Lifecycle {
                last_activity: Instant::now(),
                active: 0,
                reason: None,
            })),
            work_cancel: CancellationToken::new(),
            shutdown: CancellationToken::new(),
            idle_seconds: if user.daemon.index_refresh.is_empty() {
                user.daemon.idle_timeout_seconds.unwrap_or(600)
            } else {
                0
            },
        }))
    }
    pub(super) fn recover_unfinished(&self) -> Result<()> {
        for (id, published) in self.tasks.unfinished()? {
            let mut result = if let Some(rev) = published {
                Trace::default().task(id.as_str()).revision(&rev).event(
                    "post_publication_interrupted",
                    Some("recovery"),
                    Clock::start(),
                    serde_json::json!({"cause": ErrorCode::DaemonRestarted.as_str()}),
                );
                recovered_publication(
                    &self.store.revision_metadata(&rev)?,
                    ErrorCode::DaemonRestarted,
                    "Recovered durable publication; output was not delivered",
                )
            } else {
                TaskResult::failure("DAEMON_RESTARTED", "Task interrupted before publication", 1)
            };
            result.gate = GateState::Unknown;
            result.report = ReportState::Unknown;
            self.tasks
                .finish(&id, &result, &[], &Event::result(&result))?;
        }
        if let Err(error) = self.store.recover(true) {
            Trace::default().event(
                "recovery_cleanup_failed",
                None,
                Clock::start(),
                serde_json::json!({"code": diagnostics::safe_id(diagnostics::error_code(&error))}),
            );
        }
        Ok(())
    }
    pub fn is_draining(&self) -> bool {
        self.shutdown_reason().is_some()
    }

    pub fn shutdown_reason(&self) -> Option<ShutdownReason> {
        self.lifecycle.lock().unwrap().reason
    }

    pub fn drain(&self) {
        self.begin_shutdown(ShutdownReason::Drain);
    }

    fn begin_shutdown(&self, reason: ShutdownReason) {
        let mut state = self.lifecycle.lock().unwrap();
        let changed = state.reason.is_none()
            || state.reason == Some(ShutdownReason::Drain) && reason.cancels_work();
        let active = state.active;
        if changed {
            state.reason = Some(reason);
        }
        drop(state);
        if changed {
            Trace::default().event(
                "daemon_draining",
                None,
                Clock::start(),
                serde_json::json!({"reason": reason, "active": active}),
            );
        }
    }

    pub fn cancel_all(&self, reason: ShutdownReason) {
        self.begin_shutdown(reason);
        self.work_cancel.cancel();
        for job in self.jobs.lock().unwrap().values() {
            job.control.cancel();
        }
    }

    fn should_exit(&self) -> bool {
        let mut state = self.lifecycle.lock().unwrap();
        if state.active != 0 {
            return false;
        }
        if state.reason.is_some() {
            return true;
        }
        if self.idle_seconds > 0
            && state.last_activity.elapsed() >= Duration::from_secs(self.idle_seconds)
        {
            state.reason = Some(ShutdownReason::Idle);
            return true;
        }
        false
    }

    pub fn shutdown_token(&self) -> CancellationToken {
        self.shutdown.clone()
    }
    pub fn task(&self, id: &str) -> Result<ports::TaskSnapshot> {
        self.tasks.get(&TaskId::from(id))
    }
    pub fn task_events(&self, id: &str, after: u64) -> Result<Vec<(u64, Event)>> {
        self.tasks.events(&TaskId::from(id), after)
    }
    pub fn pin_task_replay(&self, id: &str) -> Result<codeana_storage::ReplayLease> {
        self.store.pin_replay(id)
    }
    pub fn watch_task(&self, id: &str) -> Option<TaskWatch> {
        let job = self.jobs.lock().unwrap().get(id).cloned()?;
        job.watchers.fetch_add(1, Ordering::SeqCst);
        let events = job.events.subscribe();
        Some(TaskWatch { job, events })
    }
    pub fn touch(&self) {
        self.lifecycle.lock().unwrap().last_activity = Instant::now();
    }
    pub fn active(&self) -> usize {
        self.lifecycle.lock().unwrap().active
    }
    fn begin_activity(&self) -> Option<Activity> {
        let mut state = self.lifecycle.lock().unwrap();
        if state.reason.is_some() {
            return None;
        }
        state.active += 1;
        state.last_activity = Instant::now();
        Some(Activity(self.lifecycle.clone()))
    }
    pub(super) fn begin_batch(self: &Arc<Self>) -> Result<BatchAdmission> {
        let activity = self
            .begin_activity()
            .ok_or_else(|| DomainError::new(ErrorCode::DaemonDraining, ""))?;
        Ok(BatchAdmission {
            _permit: self.scheduler.admit_batch()?,
            _activity: activity,
        })
    }
    pub(super) fn batch_token(&self) -> CancellationToken {
        self.work_cancel.child_token()
    }
    pub(super) fn close_query_readers(&self) {
        self.store.close_query_readers();
    }
    pub(super) fn query_store(&self) -> Store {
        self.store.clone()
    }
    pub fn cancel(&self, id: &str) -> Result<()> {
        self.task(id)?;
        if let Some(job) = self.jobs.lock().unwrap().get(id) {
            job.control.cancel();
        }
        Ok(())
    }
    pub fn maintenance(self: &Arc<Self>) {
        self.background_cleanup(
            Duration::from_secs(1),
            Store::reclaim_ready,
            "index_reclaim_failed",
        );
        self.background_cleanup(
            Duration::from_secs(60),
            Store::maintain_retention,
            "retention_failed",
        );
        self.background_cleanup(
            Duration::from_secs(60),
            Store::sweep_blobs,
            "blob_sweep_failed",
        );
        let e = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if e.shutdown.is_cancelled() {
                    break;
                }
                for j in e.jobs.lock().unwrap().values() {
                    if !j.detached
                        && !j.submitting.load(Ordering::SeqCst)
                        && j.watchers.load(Ordering::SeqCst) == 0
                        && j.disconnected.lock().unwrap().elapsed() > Duration::from_secs(10)
                    {
                        j.control.cancel();
                    }
                }
                if e.should_exit() {
                    e.shutdown.cancel();
                    break;
                }
            }
        });
    }
    fn background_cleanup(
        &self,
        interval: Duration,
        run: fn(&Store) -> Result<()>,
        event: &'static str,
    ) {
        let store = self.store.clone();
        let shutdown = self.shutdown.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => break,
                    _ = tokio::time::sleep(interval) => {}
                }
                let store = store.clone();
                let result = tokio::task::spawn_blocking(move || run(&store)).await;
                if let Err(error) = result
                    .map_err(anyhow::Error::from)
                    .and_then(|result| result)
                {
                    Trace::default().event(event, None, Clock::start(),
                        serde_json::json!({"code": diagnostics::safe_id(diagnostics::error_code(&error))}));
                }
            }
        });
    }
}

pub(super) struct BatchAdmission {
    _permit: Admission,
    _activity: Activity,
}

struct Lifecycle {
    last_activity: Instant,
    active: usize,
    reason: Option<ShutdownReason>,
}

pub(super) struct Activity(Arc<Mutex<Lifecycle>>);
impl Drop for Activity {
    fn drop(&mut self) {
        let mut state = self.0.lock().unwrap();
        state.active -= 1;
        state.last_activity = Instant::now();
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ShutdownReason {
    Idle,
    Drain,
    Stop,
    Signal,
}
impl ShutdownReason {
    fn cancels_work(self) -> bool {
        matches!(self, Self::Stop | Self::Signal)
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;

    #[test]
    fn registered_worktree_query_does_not_rediscover_git_identity() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let root = project.path().canonicalize().unwrap();
        let store = Store::open(home.path()).unwrap();
        let user = codeana_config::load_user(home.path()).unwrap();
        let runtime = TaskService::new(store.clone(), &user).unwrap();
        store
            .register_project(
                root.to_str().unwrap(),
                "published-project",
                "published-checkout",
            )
            .unwrap();
        let mut request = Request {
            operation: Operation::Resolve,
            project: root.to_str().unwrap().to_owned(),
            selector: "greet".into(),
            ..Default::default()
        };
        let (_, project) = bind_request(&runtime, &mut request).unwrap();
        assert_eq!(project, "published-project");
        assert_eq!(
            store.project_path(&request.project).unwrap().1,
            "published-checkout"
        );
    }

    #[test]
    fn idle_exit_and_admission_share_the_active_work_gate() {
        let home = tempfile::tempdir().unwrap();
        let runtime =
            TaskService::new(Store::open(home.path()).unwrap(), &Default::default()).unwrap();
        assert_eq!(runtime.idle_seconds, 600);
        let activity = runtime.begin_activity().unwrap();
        let backdate = || {
            runtime.lifecycle.lock().unwrap().last_activity =
                Instant::now() - Duration::from_secs(601);
        };
        backdate();
        assert!(!runtime.should_exit());
        drop(activity);
        assert!(!runtime.should_exit());
        backdate();
        assert!(runtime.should_exit());
        assert_eq!(runtime.shutdown_reason(), Some(ShutdownReason::Idle));
        assert!(runtime.begin_activity().is_none());
    }

    #[test]
    fn persistent_daemon_drains_then_cancels_admitted_work_on_stop() {
        let home = tempfile::tempdir().unwrap();
        let mut user = codeana_config::UserConfig::default();
        user.daemon.idle_timeout_seconds = Some(0);
        let runtime = TaskService::new(Store::open(home.path()).unwrap(), &user).unwrap();
        runtime.lifecycle.lock().unwrap().last_activity = Instant::now() - Duration::from_secs(601);
        assert!(!runtime.should_exit());
        let activity = runtime.begin_activity().unwrap();
        runtime.drain();
        assert!(runtime.begin_batch().is_err());
        assert!(!runtime.batch_token().is_cancelled());
        runtime.cancel_all(ShutdownReason::Stop);
        assert!(runtime.batch_token().is_cancelled());
        assert!(!runtime.should_exit());
        drop(activity);
        assert!(runtime.should_exit());
        assert_eq!(runtime.shutdown_reason(), Some(ShutdownReason::Stop));
    }
}
