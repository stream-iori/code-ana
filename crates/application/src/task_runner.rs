//! Task lifetime owns cancellation, execution and terminal persistence.
mod admission;
mod capture;
mod lifecycle;
mod recovery;
pub(crate) use recovery::TaskReconciler;
mod terminal;
mod watch;
pub use watch::{Event, TaskReplay, TaskWatch};

struct Job {
    refresh_target: Option<String>,
    query_budget: Option<ResourceBudget>,
    trace: codeana_contracts::diagnostics::Trace,
    started: codeana_contracts::diagnostics::Clock,
    events: tokio::sync::watch::Sender<bool>,
    pub control: Arc<task_runner::TaskControl>,
    accepting_cancel: AtomicBool,
    pub submitting: AtomicBool,
    pub watchers: AtomicUsize,
    pub detached: bool,
    pub disconnected: Mutex<Instant>,
}

use super::{
    BoundCommand, input_contract, output, p, ports, presentation, project_path, query_service,
    scheduler, task_runner, terminal, timings,
};
pub(super) use admission::bind_request;
use anyhow::{Result, bail, ensure};
use codeana_config::Capture;
use codeana_contracts::diagnostics::{self, Clock, Trace};
use codeana_model::{
    DomainError, ErrorCode, ExecutionState, MAX_TASK_DEADLINE_SECONDS, Operation, PublicationFence,
    PublicationState, ResourceBudget, TaskCommand, TaskId, TaskInput, TaskResult,
};
pub use lifecycle::ShutdownReason;
pub(super) use lifecycle::{Activity, TaskService};
use ports::{TaskCompletion, TaskEventWriter, TaskReader, TaskRecovery, TaskRegistration};
use scheduler::{Admission, QueryClass};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
pub(super) use terminal::task_failure;
use tokio_util::sync::CancellationToken;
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
    request: TaskInput,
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
        req: TaskInput,
        periodic: bool,
    ) -> Result<Option<String>> {
        ensure!(
            req.command.operation != Operation::Compare,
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
        let operation = req.command.operation.to_string();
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
        let lookup = runtime.scheduler.admit_lookup()?;
        let submit = runtime.clone();
        let paging = execution.paging.clone();
        let binding = trace.clone();
        let registered = tokio::task::spawn_blocking(move || {
            binding.clone().sync(|| {
                let mut request = paging.restore_request(&req)?;
                let (root, command) = admission::normalize(&mut request)?;
                if let Some(id) = admission::replay(&submit, &request)? {
                    return Ok(Registration::Existing(id));
                }
                let _registration = submit.scheduler.admit_submission()?;
                drop(lookup);
                Self::register(
                    &submit,
                    (request, root, command),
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
        let worktree = submission.command.requires_analysis();
        let refresh = submission
            .worktree
            .as_deref()
            .and_then(|target| runtime.scheduler.try_refresh(target));
        let eager = !worktree || refresh.is_some();
        // The runner owns eager capture even if its Submit RPC disconnects.
        let (accepted, ready) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (refresh_permit, capture) = if eager {
                let capture = Self::capture(&runtime, &submission, execution.queries.clone()).await;
                let _ = accepted.send(());
                (refresh, capture)
            } else {
                let _ = accepted.send(());
                match Self::await_refresh(&runtime, &submission, refresh).await {
                    Ok(permit) => (
                        Some(permit),
                        Self::capture(&runtime, &submission, execution.queries.clone()).await,
                    ),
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
        let writer = runtime.events.clone();
        let queued_id = id.clone();
        tokio::task::spawn_blocking(move || {
            writer.event(&queued_id, &Event::Progress("queued".into()))
        })
        .await??;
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
            let completion = runtime.completion.clone();
            let running_id = id.clone();
            tokio::task::spawn_blocking(move || {
                completion.running(&running_id, &Event::Progress("running".into()))
            })
            .await??;
            job.events.send_replace(false);
            let mut result = match (command, capture.transpose()?) {
                (TaskCommand::Index(command), Some(CapturedWork::Index(capture))) => {
                    execution
                        .index(
                            TaskContext::new(id.clone(), job, runtime.events.clone()),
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
                    let project = project.clone();
                    let cancellation = job.control.token.clone();
                    let trace = job.trace.clone();
                    let blocking = Clock::start();
                    tokio::task::spawn_blocking(move || {
                        trace.phase("blocking_wait", blocking);
                        timings::source_scope(trace, || {
                            operations.execute(
                                &command,
                                &project,
                                &request,
                                &cancellation,
                                runtime.active(),
                            )
                        })
                    })
                    .await??
                }
            };
            enforce_strict(req, &mut result);
            Ok::<_, anyhow::Error>(result)
        };
        let mut work = Box::pin(work);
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

pub(super) fn enforce_strict(req: &TaskInput, result: &mut TaskResult) {
    if req.strict
        && result.exit_code == 0
        && result.execution == ExecutionState::Completed
        && !result.output.evidence.meets_strict_quality()
    {
        result.reject_quality();
    }
}

pub(super) fn task_duration(req: &TaskInput) -> Duration {
    Duration::from_secs(if req.deadline_seconds == 0 {
        120
    } else {
        req.deadline_seconds
    })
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
    fn new(id: TaskId, job: &Job, events: Arc<dyn ports::TaskEventWriter>) -> Self {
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

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    use codeana_model::OperationArgs;
    use codeana_model::{Evidence, Output};
    use codeana_storage::Store;

    #[test]
    fn strict_quality_only_rejects_incomplete_successes() {
        for semantic in [true, false] {
            for enumeration in [true, false] {
                for strict in [true, false] {
                    let req = TaskInput {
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
    fn replay_precedes_new_submission_capacity() -> Result<()> {
        let home = tempfile::tempdir()?;
        let store = Store::open(home.path())?;
        let runtime = TaskService::new(store.clone(), &Default::default())?;
        let mut req = TaskInput {
            request_id: "same".into(),
            project: home.path().display().to_string(),
            command: OperationArgs {
                operation: Operation::Index,
                ..Default::default()
            },
            ..Default::default()
        };
        admission::normalize(&mut req)?;
        store.register_task("known", &req)?;
        let _full = (0..16)
            .map(|_| runtime.scheduler.admit_submission())
            .collect::<Result<Vec<_>>>()?;
        assert!(runtime.scheduler.admit_submission().is_err());
        let _lookup = runtime.scheduler.admit_lookup()?;
        assert_eq!(
            admission::replay(&runtime, &req)?.unwrap().as_str(),
            "known"
        );
        req.full = true;
        assert!(admission::replay(&runtime, &req).is_err());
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
        let mut request = TaskInput {
            project: root.to_str().unwrap().to_owned(),
            command: codeana_model::OperationArgs {
                operation: Operation::Resolve,
                selector: "greet".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let (_, project, _) = bind_request(
            &runtime,
            &mut request,
            Instant::now() + Duration::from_secs(10),
            &runtime.work_cancel,
        )
        .unwrap();
        assert_eq!(project, "published-project");
        assert_eq!(
            store.project_path(&request.project).unwrap().1,
            "published-checkout"
        );
    }
}
