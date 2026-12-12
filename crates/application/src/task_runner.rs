//! Task lifetime owns cancellation, execution and terminal persistence.
use super::*;
use codeana_contracts::diagnostics::{self, Clock, Trace};
use scheduler::{Admission, QueryClass};
/// Keep the cleanup and its resources alive across terminal write retries.
#[derive(Default)]
struct AfterReceipt(Mutex<Option<Box<dyn FnOnce() + Send>>>);

impl AfterReceipt {
    fn persist(&self, write: impl FnOnce(bool) -> Result<()>) -> Result<()> {
        let mut pending = self.0.lock().unwrap();
        write(pending.is_some())?;
        let action = pending.take();
        drop(pending);
        if let Some(action) = action {
            action();
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct TaskControl {
    pub(super) token: CancellationToken,
    pub(super) deadline: Option<Instant>,
    pub(super) publication: Arc<PublicationFence>,
    index_phase: Mutex<Option<(&'static str, Clock)>>,
    after_receipt: AfterReceipt,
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
    command: BoundCommand,
    job: Arc<Job>,
    _admission: Admission,
    _activity: Activity,
}

enum CapturedWork {
    Index(Capture),
    Text(query_service::PreparedLiveText),
}

impl CapturedWork {
    fn index(&self) -> Option<&Capture> {
        match self {
            Self::Index(capture) => Some(capture),
            Self::Text(_) => None,
        }
    }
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
        ensure!(
            req.operation != Operation::Compare,
            DomainError::new(
                ErrorCode::UnsupportedOperation,
                "compare uses the foreground Query RPC"
            )
        );
        ensure!(
            req.worktree_source.is_none(),
            DomainError::new(
                ErrorCode::UnsupportedOperation,
                "source --path --lines uses the foreground Query RPC"
            )
        );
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
        let paging = execution.paging.clone();
        let binding = trace.clone();
        let registered = tokio::task::spawn_blocking(move || {
            let _registration = registration;
            binding.clone().sync(|| {
                Self::register(
                    &submit,
                    paging.restore_request(&req)?,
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
        let refresh = submission
            .worktree
            .as_deref()
            .and_then(|target| runtime.scheduler.try_refresh(target));
        let eager = !worktree || refresh.is_some();
        // The runner owns eager capture even if its Submit RPC disconnects.
        let (accepted, ready) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (refresh_permit, capture) = if eager {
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
            drop(refresh_permit);
            Self::finish(runtime, execution, submission, result, report_capture).await;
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
            let target = project_target(&project);
            match runtime.store.active_checkout(&target) {
                None => return Ok(Registration::Skipped("unindexed", target)),
                Some(active) if active != checkout => {
                    return Ok(Registration::Skipped("inactive_checkout", target));
                }
                _ => {}
            }
        }
        runtime.touch();
        ensure!(
            !req.request_id.is_empty(),
            codeana_model::DomainError::new(codeana_model::ErrorCode::RequestIdRequired, "")
        );
        let (root, project, command) = bind_request(runtime, &mut req)?;
        let worktree = (req.operation == Operation::Index).then(|| project_target(&project));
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
                .any(|job| job.refresh_target == worktree)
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
        let queue_permit = match runtime.scheduler.admit(&command, QueryClass::of(&req)) {
            Ok(permit) => permit,
            Err(error) => {
                if let Some(id) = runtime.tasks.find(&req)? {
                    return Ok(Registration::Existing(id));
                }
                return Err(error);
            }
        };
        let query_budget = if query_service::live_text(&command).is_some() {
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
            refresh_target: worktree.clone(),
            query_budget,
            trace: trace.task(id.as_str()).project(&project),
            started,
            events: tokio::sync::watch::Sender::new(false),
            control: Arc::new(TaskControl {
                token: runtime.work_cancel.child_token(),
                publication,
                deadline: Some(deadline),
                index_phase: Mutex::new(is_index.then(|| ("awaiting_capture", Clock::start()))),
                after_receipt: AfterReceipt::default(),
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
            _admission: queue_permit,
            _activity: activity,
        })))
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

    async fn capture(
        runtime: &TaskService,
        submission: &Submission,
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
        let home = store.home.clone();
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
                        let capture =
                            capture_worktree(&store, &root, &req, &token, deadline, periodic)?;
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
                        &store,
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
    async fn finish(
        runtime: Arc<TaskService>,
        execution: crate::task_execution::TaskExecution,
        submission: Submission,
        result: Result<TaskResult>,
        report_capture: Option<Capture>,
    ) {
        let submission = Arc::new(submission);
        let prepare = submission.clone();
        let service = runtime.clone();
        let prepared = tokio::task::spawn_blocking(move || {
            prepare.job.trace.clone().sync(|| {
                Self::prepare_terminal(&service, &execution, &prepare, result, report_capture)
            })
        })
        .await;
        let mut delivery = prepared.unwrap_or_else(|err| TerminalDelivery::failure(err.into()));
        let mut delay = Duration::from_millis(50);
        loop {
            let owner = submission.clone();
            let service = runtime.clone();
            match tokio::task::spawn_blocking(move || {
                let result = owner
                    .job
                    .trace
                    .clone()
                    .sync(|| delivery.persist(&service, &owner));
                (delivery, result)
            })
            .await
            {
                Ok((receipt, Ok(()))) => {
                    receipt.notify(&runtime, &submission);
                    return;
                }
                Ok((receipt, Err(error))) => {
                    eprintln!("task persistence failed: {}: {error}", submission.id);
                    delivery = receipt;
                }
                Err(error) => {
                    eprintln!("task persistence failed: {}: {error}", submission.id);
                    delivery = TerminalDelivery::failure(error.into());
                }
            }
            // On shutdown an unfinished catalog task is owned by startup recovery.
            if runtime.is_draining() {
                return;
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(2));
        }
    }

    fn prepare_terminal(
        runtime: &TaskService,
        execution: &crate::task_execution::TaskExecution,
        submission: &Submission,
        result: Result<TaskResult>,
        report_capture: Option<Capture>,
    ) -> TerminalDelivery {
        let Submission {
            id: task,
            request: req,
            job,
            periodic,
            ..
        } = submission;
        let mut result = result.unwrap_or_else(task_failure);
        // An interrupted report cannot revoke an already durable publication.
        if req.operation == Operation::Index
            && result.publication != PublicationState::Published
            && let Ok(Some(receipt)) = runtime.tasks.committed(task)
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
        TerminalDelivery {
            result,
            records,
            coalesce,
        }
    }

    async fn run(
        runtime: &Arc<TaskService>,
        execution: &crate::task_execution::TaskExecution,
        submission: &Submission,
        capture: Option<Result<CapturedWork>>,
    ) -> (Result<TaskResult>, Option<Capture>) {
        let report_capture = capture
            .as_ref()
            .and_then(|capture| capture.as_ref().ok())
            .and_then(CapturedWork::index)
            .cloned();
        let result = Self::execute(runtime, execution, submission, capture).await;
        (result, report_capture)
    }

    async fn execute(
        runtime: &Arc<TaskService>,
        execution: &crate::task_execution::TaskExecution,
        submission: &Submission,
        capture: Option<Result<CapturedWork>>,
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
        let lock_key = if command.requires_analysis() {
            capture
                .as_ref()
                .and_then(|r| r.as_ref().ok())
                .and_then(CapturedWork::index)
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
            let mut result = match (command, capture.transpose()?) {
                (TaskCommand::Index(command), Some(CapturedWork::Index(capture))) => {
                    execution
                        .index(
                            TaskContext::new(id.clone(), job, runtime.tasks.clone()),
                            command,
                            capture,
                            &job.control.token,
                        )
                        .await?
                }
                (_, Some(CapturedWork::Text(prepared))) => {
                    let request = req.clone();
                    let project = project.clone();
                    let paging = execution.paging.clone();
                    let cancellation = job.control.token.clone();
                    tokio::task::spawn_blocking(move || {
                        prepared.execute(&paging, &request, &project, &cancellation)
                    })
                    .await??
                }
                (TaskCommand::Index(_), _) | (_, Some(CapturedWork::Index(_))) => {
                    bail!(DomainError::new(ErrorCode::CaptureRequired, ""));
                }
                (_, None) => {
                    let command = command.clone();
                    let request = req.clone();
                    let runtime = runtime.clone();
                    let operations = execution.operations.clone();
                    let cancellation = job.control.token.clone();
                    let trace = job.trace.clone();
                    let blocking = Clock::start();
                    tokio::task::spawn_blocking(move || {
                        trace.phase("blocking_wait", blocking);
                        timings::source_scope(trace, || {
                            operations.execute(&command, &request, &cancellation, runtime.active())
                        })
                    })
                    .await??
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
        // Never detach a storage operation. The future retains its permits until all
        // blocking operations and any in-flight catalog commit have actually finished.
        let outcome = work.await;
        match outcome {
            Ok(result) if result.publication == PublicationState::Published => Ok(result),
            _ => Err(reason.into()),
        }
    }
}

pub(super) fn bind_request(
    runtime: &TaskService,
    req: &mut Request,
) -> Result<(PathBuf, String, BoundCommand)> {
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
    let command = BoundCommand::bind(req, query_service::Route::compile)?;
    if !matches!(command, TaskCommand::Query(_)) {
        codeana_query::preflight(req)?;
    }
    let root = project_path(Path::new(&req.project))?;
    let path = root
        .to_str()
        .context(DomainError::new(ErrorCode::NonUtf8Project, ""))?;
    if req.operation == Operation::Compare {
        req.project = path.into();
        return Ok((root.clone(), codeana_config::identity(&root).0, command));
    }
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
    Ok((root, project, command))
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

struct TerminalDelivery {
    result: TaskResult,
    records: Vec<Event>,
    coalesce: bool,
}

impl TerminalDelivery {
    fn failure(error: anyhow::Error) -> Self {
        Self {
            result: task_failure(error),
            records: Vec::new(),
            coalesce: false,
        }
    }

    fn persist(&mut self, runtime: &TaskService, submission: &Submission) -> Result<()> {
        let started = Clock::sync();
        let Submission {
            id, worktree, job, ..
        } = submission;
        job.control.after_receipt.persist(|_has_cleanup| {
            #[cfg(debug_assertions)]
            if _has_cleanup {
                codeana_storage::test_fault(&runtime.store.home, "checkpoint_before_task_receipt")?;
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
                    runtime.tasks.as_ref(),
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

    fn notify(self, runtime: &TaskService, submission: &Submission) {
        let Submission {
            id,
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
            .world(&request.world);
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
        job.events.send_replace(true);
        runtime.jobs.lock().unwrap().remove(id);
        runtime.touch();
    }
}

fn finish_retained_task(
    tasks: &dyn TaskRepository,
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

fn recovered_publication(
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

pub(super) fn enforce_strict(req: &Request, result: &mut TaskResult) {
    if req.strict
        && result.exit_code == 0
        && result.execution == ExecutionState::Completed
        && !result.output.evidence.meets_strict_quality()
    {
        result.reject_quality();
    }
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
    let target = project_target(&project);
    let foreign = store
        .active_checkout(&target)
        .is_some_and(|owner| owner != checkout);
    ensure!(
        !foreign || request.activate && !periodic,
        DomainError::new(
            ErrorCode::InactiveCheckout,
            "run index --activate to transfer the active graph"
        )
    );
    if !request.expected_revision.is_empty() {
        ensure!(
            request.expected_revision == store.head(&target)?,
            DomainError::new(ErrorCode::HeadConflict, "")
        );
    }
    let head = store.head(&target)?;
    let captured = codeana_config::capture_index(root, request, &store.home, None, cancel.clone());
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
            crate::inputs::capture_static(root, &store.home, request, token, deadline)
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

pub(super) fn task_duration(req: &Request) -> Duration {
    Duration::from_secs(if req.deadline_seconds == 0 {
        120
    } else {
        req.deadline_seconds
    })
}

pub(super) fn delivery_events(req: &Request, result: &mut TaskResult) -> Result<Vec<Event>> {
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

/// Only this task's resources and publication control; no job registry or scheduler.
pub(super) struct TaskContext {
    pub id: TaskId,
    pub control: Arc<TaskControl>,
    pub(super) trace: Trace,
    events: Arc<dyn ports::TaskEventWriter>,
    updates: tokio::sync::watch::Sender<bool>,
}
impl TaskContext {
    #[cfg(test)]
    pub(super) fn for_test(events: Arc<dyn ports::TaskEventWriter>) -> Self {
        Self {
            id: "test".into(),
            control: Default::default(),
            trace: Default::default(),
            events,
            updates: tokio::sync::watch::channel(false).0,
        }
    }
    pub(super) fn after_receipt(&self, cleanup: impl FnOnce() + Send + 'static) {
        self.control
            .after_receipt
            .0
            .lock()
            .unwrap()
            .replace(Box::new(cleanup));
    }
    pub(super) fn diagnostic(&self, event: &'static str, data: serde_json::Value) {
        self.trace.event(event, None, Clock::start(), data);
    }
    pub(super) fn new(id: TaskId, job: &Job, events: Arc<dyn ports::TaskEventWriter>) -> Self {
        Self {
            id,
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
                Trace::default()
                    .task(id.as_str())
                    .revision(&rev.revision)
                    .event(
                        "post_publication_interrupted",
                        Some("recovery"),
                        Clock::start(),
                        serde_json::json!({"cause": ErrorCode::DaemonRestarted.as_str()}),
                    );
                recovered_publication(
                    &rev,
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
        if let Err(error) = self
            .store
            .recover(true)
            .and_then(|_| self.store.reclaim_abandoned_index_scratch())
        {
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
    pub(super) fn begin_activity(&self) -> Option<Activity> {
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
    fn strict_quality_only_rejects_incomplete_successes() {
        for semantic in [true, false] {
            for enumeration in [true, false] {
                for strict in [true, false] {
                    let req = Request {
                        strict,
                        ..Default::default()
                    };
                    let mut result = TaskResult::success(Output {
                        evidence: Evidence {
                            semantic,
                            enumeration,
                            ..Default::default()
                        },
                        ..Default::default()
                    });
                    enforce_strict(&req, &mut result);
                    assert_eq!(
                        result.exit_code,
                        if strict && !(semantic && enumeration) {
                            3
                        } else {
                            0
                        }
                    );
                    let mut failure = TaskResult::failure("CANCELLED", "cancelled", 1);
                    enforce_strict(&req, &mut failure);
                    assert_eq!(failure.exit_code, 1);
                }
            }
        }
    }

    #[test]
    fn cleanup_runs_once_after_successful_receipt_retry() -> Result<()> {
        let calls = Arc::new(AtomicUsize::default());
        let observed = calls.clone();
        let cleanup = AfterReceipt(Mutex::new(Some(Box::new(move || {
            observed.fetch_add(1, Ordering::SeqCst);
        }))));
        assert!(cleanup.persist(|_| bail!("write failed")).is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        cleanup.persist(|pending| {
            assert!(pending);
            Ok(())
        })?;
        cleanup.persist(|pending| {
            assert!(!pending);
            Ok(())
        })?;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        Ok(())
    }

    #[test]
    fn task_context_writes_progress_through_the_event_port() -> Result<()> {
        struct Writer;
        impl ports::TaskEventWriter for Writer {
            fn event(&self, id: &TaskId, event: &Event) -> Result<u64> {
                assert_eq!(id.as_str(), "example");
                assert!(matches!(event, Event::Progress(phase) if phase == "ready"));
                Ok(12)
            }
        }
        let (updates, observed) = tokio::sync::watch::channel(true);
        let context = TaskContext {
            id: "example".into(),
            control: Default::default(),
            trace: Default::default(),
            events: Arc::new(Writer),
            updates,
        };
        assert_eq!(context.event(&Event::Progress("ready".into()))?, 12);
        assert!(!*observed.borrow());
        Ok(())
    }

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
        let (_, project, _) = bind_request(&runtime, &mut request).unwrap();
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
